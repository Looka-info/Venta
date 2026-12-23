//! Dependency-Aware Instruction Scheduling for Vanta MIR.
//!
//! Reorders independent instructions within each basic block to minimize critical path
//! execution latency and hide memory and arithmetic latencies before physical register allocation,
//! while strictly preserving RAW, WAR, and WAW data and memory dependencies.

use crate::ir::*;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstructionScheduleStats {
    pub blocks_scheduled: usize,
    pub instructions_scheduled: usize,
    pub instructions_reordered: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MemEffect {
    None,
    ReadSlot(SlotId),
    WriteSlot(SlotId),
    ReadIndirect,
    WriteIndirect,
    Barrier, // Unknown side effects / function call
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SchedCandidate {
    node_idx: usize,
    height: u32,
    latency: u32,
    num_successors: usize,
    original_idx: usize,
}

impl Ord for SchedCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // Highest height first (critical path)
        self.height
            .cmp(&other.height)
            // Highest latency first
            .then_with(|| self.latency.cmp(&other.latency))
            // Most successors first
            .then_with(|| self.num_successors.cmp(&other.num_successors))
            // Lowest original index first (deterministic tie-breaker)
            .then_with(|| other.original_idx.cmp(&self.original_idx))
    }
}

impl PartialOrd for SchedCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub struct InstructionScheduler;

impl InstructionScheduler {
    /// Runs instruction scheduling on a single MIR function.
    pub fn run_on_function(func: &mut MirFunction) -> (bool, InstructionScheduleStats) {
        let mut overall_changed = false;
        let mut stats = InstructionScheduleStats::default();

        for block in &mut func.blocks {
            if block.instructions.len() <= 1 {
                continue;
            }

            // Separate leading Phi instructions from non-Phi instructions
            let phi_count = block
                .instructions
                .iter()
                .take_while(|i| matches!(i, Instruction::Phi { .. }))
                .count();
            if block.instructions.len() - phi_count <= 1 {
                continue;
            }

            let non_phis: Vec<Instruction> = block.instructions.drain(phi_count..).collect();
            let n = non_phis.len();
            stats.instructions_scheduled += n;
            stats.blocks_scheduled += 1;

            // 1. Analyze defs, uses, and memory effects for each non-Phi instruction
            let mut defs: Vec<Vec<ValueId>> = Vec::with_capacity(n);
            let mut uses: Vec<Vec<ValueId>> = Vec::with_capacity(n);
            let mut mem_effects: Vec<MemEffect> = Vec::with_capacity(n);
            let mut latencies: Vec<u32> = Vec::with_capacity(n);
            let mut can_trap: Vec<bool> = Vec::with_capacity(n);

            for inst in &non_phis {
                let (d, u) = Self::get_defs_and_uses(inst);
                let mem = Self::get_mem_effect(inst);
                let lat = Self::get_latency(inst);
                let trap = Self::is_potentially_trapping(inst);

                defs.push(d);
                uses.push(u);
                mem_effects.push(mem);
                latencies.push(lat);
                can_trap.push(trap);
            }

            // 2. Build Dependency DAG: edges[u] contains all v where u must execute before v
            let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
            let mut in_degrees: Vec<usize> = vec![0; n];

            // Map each defined ValueId to the instruction index that defines it
            let mut val_def_map: HashMap<ValueId, usize> = HashMap::new();
            for (i, d_list) in defs.iter().enumerate() {
                for &d in d_list {
                    val_def_map.insert(d, i);
                }
            }

            // Memory dependencies via last-access chains instead of
            // comparing every pair of instructions, which made
            // scheduling a block of n instructions O(n^2) (and built
            // O(n^2) edges between independent memory ops). Each
            // instruction depends on the most recent conflicting
            // access; earlier conflicting accesses are already ordered
            // before that one by the same chains.
            let mut last_writer_slot: HashMap<SlotId, usize> = HashMap::new();
            let mut readers_slot: HashMap<SlotId, Vec<usize>> = HashMap::new();
            let mut last_indirect_writer: Option<usize> = None;
            let mut indirect_readers: Vec<usize> = Vec::new();
            let mut slot_readers_any: Vec<usize> = Vec::new();
            let mut last_barrier: Option<usize> = None;
            let mut last_trap: Option<usize> = None;
            // Memory ops not yet ordered before a barrier or indirect
            // write. A barrier must depend on every one of them, not
            // just the latest: independent slot stores are not chained
            // to each other, so depending only on the last would let a
            // call move before an earlier store. The list is cleared
            // by each barrier/indirect write, so total edges stay O(n).
            let mut outstanding_mem: Vec<usize> = Vec::new();
            let mut slot_writers_outstanding: Vec<usize> = Vec::new();
            let mut mem_since_trap: Vec<usize> = Vec::new();

            for v in 0..n {
                let mut pred_set = HashSet::new();

                // RAW Data Dependency
                for &u_val in &uses[v] {
                    if let Some(&u) = val_def_map.get(&u_val) {
                        if u < v {
                            pred_set.insert(u);
                        }
                    }
                }

                let v_mem = &mem_effects[v];
                let add = |pred_set: &mut HashSet<usize>, u: Option<usize>| {
                    if let Some(u) = u {
                        pred_set.insert(u);
                    }
                };
                match v_mem {
                    MemEffect::None => {
                        if can_trap[v] {
                            pred_set.extend(mem_since_trap.iter().copied());
                            add(&mut pred_set, last_trap);
                        }
                    }
                    MemEffect::ReadSlot(slot) => {
                        add(&mut pred_set, last_writer_slot.get(slot).copied());
                        add(&mut pred_set, last_indirect_writer);
                        add(&mut pred_set, last_barrier);
                    }
                    MemEffect::WriteSlot(slot) => {
                        add(&mut pred_set, last_writer_slot.get(slot).copied());
                        if let Some(readers) = readers_slot.get(slot) {
                            pred_set.extend(readers.iter().copied());
                        }
                        add(&mut pred_set, last_indirect_writer);
                        pred_set.extend(indirect_readers.iter().copied());
                        add(&mut pred_set, last_barrier);
                    }
                    MemEffect::ReadIndirect => {
                        add(&mut pred_set, last_indirect_writer);
                        pred_set.extend(slot_writers_outstanding.iter().copied());
                        add(&mut pred_set, last_barrier);
                    }
                    MemEffect::WriteIndirect => {
                        pred_set.extend(outstanding_mem.iter().copied());
                        add(&mut pred_set, last_barrier);
                    }
                    MemEffect::Barrier => {
                        pred_set.extend(outstanding_mem.iter().copied());
                    }
                }
                if *v_mem != MemEffect::None {
                    add(&mut pred_set, last_trap);
                }
                pred_set.remove(&v);

                for &u in &pred_set {
                    edges[u].push(v);
                    in_degrees[v] += 1;
                }

                // Update last-access state.
                match v_mem {
                    MemEffect::None => {}
                    MemEffect::ReadSlot(slot) => {
                        readers_slot.entry(*slot).or_default().push(v);
                        slot_readers_any.push(v);
                    }
                    MemEffect::WriteSlot(slot) => {
                        last_writer_slot.insert(*slot, v);
                        readers_slot.remove(slot);
                        slot_writers_outstanding.push(v);
                        indirect_readers.clear();
                        slot_readers_any.clear();
                    }
                    MemEffect::ReadIndirect => {
                        indirect_readers.push(v);
                        slot_writers_outstanding.clear();
                    }
                    MemEffect::WriteIndirect => {
                        last_indirect_writer = Some(v);
                        indirect_readers.clear();
                        slot_readers_any.clear();
                        readers_slot.clear();
                        slot_writers_outstanding.clear();
                        outstanding_mem.clear();
                    }
                    MemEffect::Barrier => {
                        last_barrier = Some(v);
                        indirect_readers.clear();
                        slot_readers_any.clear();
                        readers_slot.clear();
                        slot_writers_outstanding.clear();
                        outstanding_mem.clear();
                    }
                }
                if *v_mem != MemEffect::None {
                    outstanding_mem.push(v);
                    mem_since_trap.push(v);
                }
                if can_trap[v] {
                    last_trap = Some(v);
                    mem_since_trap.clear();
                }
            }

            // 3. Compute Critical Path Height for each instruction
            let mut heights: Vec<u32> = vec![0; n];
            // Compute heights in reverse topological order (bottom-up from n-1 to 0)
            for u in (0..n).rev() {
                let max_succ_height = edges[u].iter().map(|&v| heights[v]).max().unwrap_or(0);
                heights[u] = latencies[u] + max_succ_height;
            }

            // 4. List Scheduling with Priority Queue
            let mut ready_heap = BinaryHeap::new();
            for i in 0..n {
                if in_degrees[i] == 0 {
                    ready_heap.push(SchedCandidate {
                        node_idx: i,
                        height: heights[i],
                        latency: latencies[i],
                        num_successors: edges[i].len(),
                        original_idx: i,
                    });
                }
            }

            let mut scheduled_order: Vec<usize> = Vec::with_capacity(n);

            while let Some(cand) = ready_heap.pop() {
                let u = cand.node_idx;
                scheduled_order.push(u);

                for &v in &edges[u] {
                    in_degrees[v] -= 1;
                    if in_degrees[v] == 0 {
                        ready_heap.push(SchedCandidate {
                            node_idx: v,
                            height: heights[v],
                            latency: latencies[v],
                            num_successors: edges[v].len(),
                            original_idx: v,
                        });
                    }
                }
            }

            // In case of cycles (should not happen in DAG), fallback to appending any remaining
            if scheduled_order.len() < n {
                for i in 0..n {
                    if !scheduled_order.contains(&i) {
                        scheduled_order.push(i);
                    }
                }
            }

            // 5. Check if reordering occurred
            let mut reordered = false;
            for (idx, &orig_idx) in scheduled_order.iter().enumerate() {
                if idx != orig_idx {
                    reordered = true;
                    break;
                }
            }

            if reordered {
                overall_changed = true;
                stats.instructions_reordered += n;
            }

            // Assemble final instructions
            let mut final_instructions = Vec::with_capacity(phi_count + n);
            // Append phi instructions unchanged
            for _ in 0..phi_count {
                final_instructions.push(block.instructions.remove(0));
            }
            // Append scheduled non-phi instructions
            for &idx in &scheduled_order {
                final_instructions.push(non_phis[idx].clone());
            }

            block.instructions = final_instructions;
        }

        (overall_changed, stats)
    }

    /// Identifies all ValueIds defined and used by an instruction.
    fn get_defs_and_uses(inst: &Instruction) -> (Vec<ValueId>, Vec<ValueId>) {
        let mut defs = Vec::new();
        let mut uses = Vec::new();

        match inst {
            Instruction::ConstInt { dest, .. } | Instruction::ConstBool { dest, .. } => {
                defs.push(*dest);
            }
            Instruction::SlotAddr { dest, .. } => {
                defs.push(*dest);
            }
            Instruction::Load { dest, .. } => {
                defs.push(*dest);
            }
            Instruction::Store { val, .. } => {
                uses.push(*val);
            }
            Instruction::Binary { dest, lhs, rhs, .. } => {
                defs.push(*dest);
                uses.push(*lhs);
                uses.push(*rhs);
            }
            Instruction::Unary { dest, operand, .. } => {
                defs.push(*dest);
                uses.push(*operand);
            }
            Instruction::Call { dest, args, .. } => {
                if let Some(d) = dest {
                    defs.push(*d);
                }
                for a in args {
                    uses.push(*a);
                }
            }
            Instruction::CallIndirect {
                dest,
                callee_ptr,
                args,
                ..
            } => {
                if let Some(d) = dest {
                    defs.push(*d);
                }
                uses.push(*callee_ptr);
                for a in args {
                    uses.push(*a);
                }
            }
            Instruction::VtableAddr { dest, .. } => {
                defs.push(*dest);
            }
            Instruction::IndexAddr { dest, index, .. } => {
                defs.push(*dest);
                uses.push(*index);
            }
            Instruction::IndexPtrAddr {
                dest,
                base_ptr,
                index,
                ..
            } => {
                defs.push(*dest);
                uses.push(*base_ptr);
                uses.push(*index);
            }
            Instruction::FieldAddr { dest, base_ptr, .. } => {
                defs.push(*dest);
                uses.push(*base_ptr);
            }
            Instruction::LoadIndirect { dest, addr, .. } => {
                defs.push(*dest);
                uses.push(*addr);
            }
            Instruction::StoreIndirect { addr, val }
            | Instruction::StoreIndirect32 { addr, val } => {
                uses.push(*addr);
                uses.push(*val);
            }
            Instruction::StrSlice {
                dest_ptr, dest_len, ..
            } => {
                defs.push(*dest_ptr);
                defs.push(*dest_len);
            }
            Instruction::StoreSlice { ptr, len, .. } => {
                uses.push(*ptr);
                uses.push(*len);
            }
            Instruction::LoadSlice {
                dest_ptr, dest_len, ..
            } => {
                defs.push(*dest_ptr);
                defs.push(*dest_len);
            }
            Instruction::Phi { dest, inputs, .. } => {
                defs.push(*dest);
                for (_, v) in inputs {
                    uses.push(*v);
                }
            }
            Instruction::Copy { dest, src, .. } => {
                defs.push(*dest);
                uses.push(*src);
            }
        }

        (defs, uses)
    }

    /// Identifies the memory effect classification of an instruction.
    fn get_mem_effect(inst: &Instruction) -> MemEffect {
        match inst {
            Instruction::Load { slot, .. } => MemEffect::ReadSlot(*slot),
            Instruction::Store { slot, .. } => MemEffect::WriteSlot(*slot),
            Instruction::LoadSlice { slot, .. } => MemEffect::ReadSlot(*slot),
            Instruction::StoreSlice { slot, .. } => MemEffect::WriteSlot(*slot),
            Instruction::LoadIndirect { .. } => MemEffect::ReadIndirect,
            Instruction::StoreIndirect { .. } | Instruction::StoreIndirect32 { .. } => {
                MemEffect::WriteIndirect
            }
            Instruction::Call { .. } | Instruction::CallIndirect { .. } => MemEffect::Barrier,
            _ => MemEffect::None,
        }
    }

    /// Estimated x86-64 execution latency for an instruction.
    fn get_latency(inst: &Instruction) -> u32 {
        match inst {
            Instruction::Binary { op, .. } => match op {
                MirBinaryOp::Div | MirBinaryOp::Rem => 20,
                MirBinaryOp::Mul => 3,
                _ => 1,
            },
            Instruction::Call { .. } | Instruction::CallIndirect { .. } => 15,
            Instruction::LoadIndirect { .. }
            | Instruction::LoadSlice { .. }
            | Instruction::Load { .. } => 4,
            _ => 1,
        }
    }

    /// Whether an instruction can potentially trap.
    fn is_potentially_trapping(inst: &Instruction) -> bool {
        match inst {
            Instruction::Binary { op, .. } => matches!(op, MirBinaryOp::Div | MirBinaryOp::Rem),
            Instruction::Call { .. } | Instruction::CallIndirect { .. } => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanta_sema::Type;
    use vanta_source::Span;

    fn func_with(instructions: Vec<Instruction>) -> MirFunction {
        MirFunction {
            name: "test".into(),
            params: Vec::new(),
            ret_type: Type::Unit,
            slots: Vec::new(),
            blocks: vec![BasicBlock {
                id: BlockId(1),
                name: "entry".into(),
                instructions,
                terminator: Some(Terminator::Return(None)),
            }],
            span: Span::dummy(),
            slot_spans: HashMap::new(),
            val_spans: HashMap::new(),
            terminator_spans: HashMap::new(),
        }
    }

    #[test]
    fn test_scheduler_preserves_same_slot_memory_order() {
        // Store, load, store, load on one slot must keep relative
        // order even though independent consts may move around them.
        let mut insts = Vec::new();
        for i in 0..50u32 {
            insts.push(Instruction::ConstInt {
                dest: ValueId(100 + i),
                val: i as i64,
                ty: Type::I64,
            });
            insts.push(Instruction::Store {
                slot: SlotId(1),
                val: ValueId(100 + i),
            });
            insts.push(Instruction::Load {
                dest: ValueId(200 + i),
                slot: SlotId(1),
                ty: Type::I64,
            });
        }
        let mut func = func_with(insts);
        InstructionScheduler::run_on_function(&mut func);
        let mem_order: Vec<String> = func.blocks[0]
            .instructions
            .iter()
            .filter_map(|inst| match inst {
                Instruction::Store { val, .. } => Some(format!("store{}", val.0)),
                Instruction::Load { dest, .. } => Some(format!("load{}", dest.0)),
                _ => None,
            })
            .collect();
        let mut expected = Vec::new();
        for i in 0..50u32 {
            expected.push(format!("store{}", 100 + i));
            expected.push(format!("load{}", 200 + i));
        }
        assert_eq!(mem_order, expected);
    }

    #[test]
    fn test_scheduler_large_independent_block() {
        // Regression: dependency building compared every pair, so a
        // block like this was O(n^2). It must simply complete with
        // every instruction present exactly once.
        let mut insts = Vec::new();
        for i in 0..5000u32 {
            insts.push(Instruction::ConstInt {
                dest: ValueId(i + 1),
                val: i as i64,
                ty: Type::I64,
            });
            insts.push(Instruction::Store {
                slot: SlotId(i + 1),
                val: ValueId(i + 1),
            });
        }
        let mut func = func_with(insts);
        InstructionScheduler::run_on_function(&mut func);
        assert_eq!(func.blocks[0].instructions.len(), 10000);
    }

    #[test]
    fn test_scheduler_barrier_after_all_outstanding_stores() {
        // Independent stores to distinct slots are not chained to
        // each other; a call must still depend on every one, not
        // only the most recent store.
        let mut insts = Vec::new();
        for i in 0..20u32 {
            insts.push(Instruction::ConstInt {
                dest: ValueId(i + 1),
                val: i as i64,
                ty: Type::I64,
            });
            insts.push(Instruction::Store {
                slot: SlotId(i + 1),
                val: ValueId(i + 1),
            });
        }
        insts.push(Instruction::Call {
            dest: None,
            callee: "sink".into(),
            args: Vec::new(),
            ret_type: Type::Unit,
        });
        let mut func = func_with(insts);
        InstructionScheduler::run_on_function(&mut func);
        let call_pos = func.blocks[0]
            .instructions
            .iter()
            .position(|inst| matches!(inst, Instruction::Call { .. }))
            .unwrap();
        let last_store_pos = func.blocks[0]
            .instructions
            .iter()
            .rposition(|inst| matches!(inst, Instruction::Store { .. }))
            .unwrap();
        assert!(call_pos > last_store_pos);
    }
}
