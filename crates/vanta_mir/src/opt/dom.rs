//! Dominator Tree and Control Flow Graph Analysis for Vanta MIR.
//!
//! Provides dominance analysis, immediate dominators (idom), dominator tree
//! construction, and dominance frontier calculation.

use crate::ir::*;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct DominatorTree {
    pub entry: BlockId,
    pub reachable_blocks: Vec<BlockId>,
    pub predecessors: HashMap<BlockId, Vec<BlockId>>,
    pub successors: HashMap<BlockId, Vec<BlockId>>,
    pub idom: HashMap<BlockId, BlockId>,
    /// DFS entry/exit times in the dominator tree. `a` dominates `b`
    /// iff a's interval contains b's, giving O(1) dominance queries
    /// with O(blocks) memory instead of a dominator set per block.
    dom_tin: HashMap<BlockId, u32>,
    dom_tout: HashMap<BlockId, u32>,
    pub dom_children: HashMap<BlockId, Vec<BlockId>>,
}

impl DominatorTree {
    /// Computes the CFG and dominator tree for a function.
    pub fn compute(func: &MirFunction) -> Option<Self> {
        if func.blocks.is_empty() {
            return None;
        }

        let entry = func.blocks[0].id;
        let (reachable_blocks, predecessors, successors) = Self::compute_cfg(func, entry);
        if reachable_blocks.is_empty() {
            return None;
        }

        let idom = Self::compute_immediate_dominators(entry, &predecessors, &successors);
        let dom_children = Self::compute_dom_children(&reachable_blocks, entry, &idom);
        let (dom_tin, dom_tout) = Self::compute_dom_intervals(entry, &dom_children);

        Some(Self {
            entry,
            reachable_blocks,
            predecessors,
            successors,
            idom,
            dom_tin,
            dom_tout,
            dom_children,
        })
    }

    /// Returns true if basic block `a` dominates basic block `b`.
    pub fn dominates(&self, a: BlockId, b: BlockId) -> bool {
        match (
            self.dom_tin.get(&a),
            self.dom_tout.get(&a),
            self.dom_tin.get(&b),
            self.dom_tout.get(&b),
        ) {
            (Some(&a_in), Some(&a_out), Some(&b_in), Some(&b_out)) => {
                a_in <= b_in && b_out <= a_out
            }
            _ => false,
        }
    }

    /// Returns true if basic block `a` strictly dominates basic block `b`.
    pub fn strictly_dominates(&self, a: BlockId, b: BlockId) -> bool {
        a != b && self.dominates(a, b)
    }

    /// Returns the immediate dominator of `b`, if any.
    pub fn idom_of(&self, b: BlockId) -> Option<BlockId> {
        self.idom.get(&b).copied()
    }

    /// Returns the children of `b` in the dominator tree.
    pub fn children_of(&self, b: BlockId) -> &[BlockId] {
        self.dom_children
            .get(&b)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Computes Dominance Frontiers for all reachable blocks.
    pub fn compute_dominance_frontiers(&self) -> HashMap<BlockId, HashSet<BlockId>> {
        let mut df: HashMap<BlockId, HashSet<BlockId>> = HashMap::new();
        for &b in &self.reachable_blocks {
            df.entry(b).or_default();
        }

        // For each node B with multiple predecessors:
        for &b in &self.reachable_blocks {
            let p_list = match self.predecessors.get(&b) {
                Some(p) => p,
                None => continue,
            };
            if p_list.len() >= 2 {
                let b_idom = self.idom.get(&b).copied();
                for &p in p_list {
                    let mut runner = p;
                    while Some(runner) != b_idom {
                        df.entry(runner).or_default().insert(b);
                        if let Some(&next_runner) = self.idom.get(&runner) {
                            runner = next_runner;
                        } else {
                            break;
                        }
                    }
                }
            }
        }

        df
    }

    /// Computes reachable blocks and predecessor/successor maps.
    #[allow(clippy::type_complexity)]
    fn compute_cfg(
        func: &MirFunction,
        entry: BlockId,
    ) -> (
        Vec<BlockId>,
        HashMap<BlockId, Vec<BlockId>>,
        HashMap<BlockId, Vec<BlockId>>,
    ) {
        let mut reachable = HashSet::new();
        let mut worklist = vec![entry];
        reachable.insert(entry);

        let block_map: HashMap<BlockId, &BasicBlock> =
            func.blocks.iter().map(|b| (b.id, b)).collect();

        while let Some(b_id) = worklist.pop() {
            if let Some(b) = block_map.get(&b_id) {
                if let Some(ref term) = b.terminator {
                    match term {
                        Terminator::Branch(t) => {
                            if reachable.insert(*t) {
                                worklist.push(*t);
                            }
                        }
                        Terminator::CondBranch {
                            then_block,
                            else_block,
                            ..
                        } => {
                            if reachable.insert(*then_block) {
                                worklist.push(*then_block);
                            }
                            if reachable.insert(*else_block) {
                                worklist.push(*else_block);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut predecessors: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
        let mut successors: HashMap<BlockId, Vec<BlockId>> = HashMap::new();

        for b_id in &reachable {
            predecessors.entry(*b_id).or_default();
            successors.entry(*b_id).or_default();
        }

        for &b_id in &reachable {
            if let Some(b) = block_map.get(&b_id) {
                if let Some(ref term) = b.terminator {
                    match term {
                        Terminator::Branch(t) => {
                            if reachable.contains(t) {
                                successors.get_mut(&b_id).unwrap().push(*t);
                                predecessors.get_mut(t).unwrap().push(b_id);
                            }
                        }
                        Terminator::CondBranch {
                            then_block,
                            else_block,
                            ..
                        } => {
                            if reachable.contains(then_block) {
                                successors.get_mut(&b_id).unwrap().push(*then_block);
                                predecessors.get_mut(then_block).unwrap().push(b_id);
                            }
                            if reachable.contains(else_block) {
                                successors.get_mut(&b_id).unwrap().push(*else_block);
                                predecessors.get_mut(else_block).unwrap().push(b_id);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let reachable_blocks: Vec<BlockId> = func
            .blocks
            .iter()
            .map(|b| b.id)
            .filter(|id| reachable.contains(id))
            .collect();

        (reachable_blocks, predecessors, successors)
    }

    /// Immediate dominators via the Cooper-Harvey-Kennedy iterative
    /// algorithm: reverse postorder plus finger intersection.
    /// O(blocks) memory; the previous set-based fixed point stored a
    /// full dominator set per block and cloned/intersected hash sets
    /// every iteration, which dominated -O1 compile time on
    /// block-heavy functions and was recomputed by eight passes.
    fn compute_immediate_dominators(
        entry: BlockId,
        preds: &HashMap<BlockId, Vec<BlockId>>,
        succs: &HashMap<BlockId, Vec<BlockId>>,
    ) -> HashMap<BlockId, BlockId> {
        // Reverse postorder from entry (iterative DFS).
        let mut postorder: Vec<BlockId> = Vec::new();
        let mut visited: HashSet<BlockId> = HashSet::new();
        let mut stack: Vec<(BlockId, bool)> = vec![(entry, false)];
        visited.insert(entry);
        while let Some((b, expanded)) = stack.pop() {
            if expanded {
                postorder.push(b);
                continue;
            }
            stack.push((b, true));
            if let Some(next) = succs.get(&b) {
                for &n in next {
                    if visited.insert(n) {
                        stack.push((n, false));
                    }
                }
            }
        }
        let rpo: Vec<BlockId> = postorder.iter().rev().copied().collect();
        let rpo_index: HashMap<BlockId, usize> =
            rpo.iter().enumerate().map(|(i, &b)| (b, i)).collect();

        fn intersect(
            mut a: BlockId,
            mut b: BlockId,
            idom: &HashMap<BlockId, BlockId>,
            rpo_index: &HashMap<BlockId, usize>,
        ) -> BlockId {
            while a != b {
                while rpo_index[&a] > rpo_index[&b] {
                    a = idom[&a];
                }
                while rpo_index[&b] > rpo_index[&a] {
                    b = idom[&b];
                }
            }
            a
        }

        let mut idom: HashMap<BlockId, BlockId> = HashMap::new();
        idom.insert(entry, entry);
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &rpo {
                if b == entry {
                    continue;
                }
                let p_list = match preds.get(&b) {
                    Some(p) if !p.is_empty() => p,
                    _ => continue,
                };
                // First predecessor with an idom already assigned.
                let mut new_idom = match p_list.iter().find(|p| idom.contains_key(p)) {
                    Some(&p) => p,
                    None => continue,
                };
                for &p in p_list {
                    if p != new_idom && idom.contains_key(&p) {
                        new_idom = intersect(p, new_idom, &idom, &rpo_index);
                    }
                }
                if idom.get(&b) != Some(&new_idom) {
                    idom.insert(b, new_idom);
                    changed = true;
                }
            }
        }
        idom.remove(&entry);
        idom
    }

    /// DFS entry/exit times over the dominator tree for O(1)
    /// dominance queries.
    fn compute_dom_intervals(
        entry: BlockId,
        dom_children: &HashMap<BlockId, Vec<BlockId>>,
    ) -> (HashMap<BlockId, u32>, HashMap<BlockId, u32>) {
        let mut tin = HashMap::new();
        let mut tout = HashMap::new();
        let mut timer: u32 = 0;
        let mut stack: Vec<(BlockId, bool)> = vec![(entry, false)];
        while let Some((b, expanded)) = stack.pop() {
            if expanded {
                tout.insert(b, timer);
                timer += 1;
                continue;
            }
            tin.insert(b, timer);
            timer += 1;
            stack.push((b, true));
            if let Some(children) = dom_children.get(&b) {
                for &c in children.iter().rev() {
                    stack.push((c, false));
                }
            }
        }
        (tin, tout)
    }

    /// Computes children in the dominator tree.
    fn compute_dom_children(
        reachable_blocks: &[BlockId],
        entry: BlockId,
        idom: &HashMap<BlockId, BlockId>,
    ) -> HashMap<BlockId, Vec<BlockId>> {
        let mut dom_children: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
        for &b in reachable_blocks {
            dom_children.entry(b).or_default();
        }
        for (&b, &parent) in idom {
            if b != entry {
                dom_children.entry(parent).or_default().push(b);
            }
        }
        dom_children
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanta_sema::Type;
    use vanta_source::Span;

    fn func_from_edges(n: u32, edges: &[(u32, u32)]) -> MirFunction {
        let mut succ: HashMap<u32, Vec<u32>> = HashMap::new();
        for &(a, b) in edges {
            succ.entry(a).or_default().push(b);
        }
        let blocks = (0..n)
            .map(|i| {
                let terminator = match succ.get(&i).map(|v| v.as_slice()) {
                    Some([t]) => Some(Terminator::Branch(BlockId(*t))),
                    Some([t, e, ..]) => Some(Terminator::CondBranch {
                        cond: ValueId(1),
                        then_block: BlockId(*t),
                        else_block: BlockId(*e),
                    }),
                    _ => Some(Terminator::Return(None)),
                };
                BasicBlock {
                    id: BlockId(i),
                    name: format!("bb{}", i),
                    instructions: Vec::new(),
                    terminator,
                }
            })
            .collect();
        MirFunction {
            name: "test".into(),
            params: Vec::new(),
            ret_type: Type::Unit,
            slots: Vec::new(),
            blocks,
            span: Span::dummy(),
            slot_spans: HashMap::new(),
            val_spans: HashMap::new(),
            terminator_spans: HashMap::new(),
        }
    }

    /// Brute-force dominator sets, the old algorithm, as oracle.
    fn brute_dom_sets(tree: &DominatorTree) -> HashMap<BlockId, HashSet<BlockId>> {
        let all: HashSet<BlockId> = tree.reachable_blocks.iter().copied().collect();
        let mut dom: HashMap<BlockId, HashSet<BlockId>> = tree
            .reachable_blocks
            .iter()
            .map(|&b| {
                (
                    b,
                    if b == tree.entry {
                        HashSet::from([tree.entry])
                    } else {
                        all.clone()
                    },
                )
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &tree.reachable_blocks {
                if b == tree.entry {
                    continue;
                }
                let preds = &tree.predecessors[&b];
                if preds.is_empty() {
                    continue;
                }
                let mut new_dom = dom[&preds[0]].clone();
                for p in &preds[1..] {
                    new_dom.retain(|d| dom[p].contains(d));
                }
                new_dom.insert(b);
                if dom[&b] != new_dom {
                    dom.insert(b, new_dom);
                    changed = true;
                }
            }
        }
        dom
    }

    #[test]
    fn test_dominators_match_brute_force_on_generated_cfgs() {
        // Deterministic LCG-generated CFGs: branches, loops, joins,
        // unreachable blocks.
        let mut seed: u64 = 0x5eed_1234;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as u32
        };
        for _case in 0..200 {
            let n = 2 + next() % 24;
            let mut edges = Vec::new();
            for i in 0..n {
                let outs = next() % 3;
                for _ in 0..outs {
                    edges.push((i, next() % n));
                }
            }
            let func = func_from_edges(n, &edges);
            let tree = DominatorTree::compute(&func).unwrap();
            let oracle = brute_dom_sets(&tree);
            for a in 0..n {
                for b in 0..n {
                    let expected = oracle
                        .get(&BlockId(b))
                        .map(|s| s.contains(&BlockId(a)))
                        .unwrap_or(false);
                    assert_eq!(
                        tree.dominates(BlockId(a), BlockId(b)),
                        expected,
                        "dominates({}, {}) n={} edges={:?}",
                        a,
                        b,
                        n,
                        edges
                    );
                }
            }
            // idom is the deepest strict dominator per the oracle.
            for &b in &tree.reachable_blocks {
                if b == tree.entry {
                    assert_eq!(tree.idom_of(b), None);
                } else {
                    let idom = tree.idom_of(b).expect("reachable block has idom");
                    assert!(oracle[&b].contains(&idom) && idom != b);
                    for &d in &oracle[&b] {
                        if d != b && d != idom {
                            assert!(
                                oracle[&idom].contains(&d),
                                "idom {:?} of {:?} not below strict dominator {:?}",
                                idom,
                                b,
                                d
                            );
                        }
                    }
                }
            }
        }
    }
}
