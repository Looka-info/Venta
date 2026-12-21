#!/usr/bin/env node

/**
 * Vanta Native Binary Provisioner for NPM
 *
 * Automatically provisions the official native Vanta toolchain (vantac, vanta,
 * runtime archive, and standard library) for Linux, Windows, and macOS.
 */

const fs = require('fs');
const path = require('path');
const { execSync, execFileSync } = require('child_process');
const https = require('https');
const crypto = require('crypto');

const VERSION = 'v1.0-RC2';

function getTargetTriple(plat = process.platform, a = process.arch) {
  if (plat === 'win32') {
    return 'x86_64-pc-windows-msvc';
  } else if (plat === 'darwin') {
    return (a === 'arm64') ? 'aarch64-apple-darwin' : 'x86_64-apple-darwin';
  } else {
    return (a === 'arm64') ? 'aarch64-unknown-linux-gnu' : 'x86_64-unknown-linux-gnu';
  }
}

function getBinaryNames(plat = process.platform) {
  const ext = plat === 'win32' ? '.exe' : '';
  return {
    vantac: `vantac${ext}`,
    ventac: `ventac${ext}`,
    vanta: `vanta${ext}`,
    venta: `venta${ext}`,
  };
}

const platform = process.platform;
const arch = process.arch;

let target = getTargetTriple(platform, arch);
let isZip = platform === 'win32';

const ARCHIVE_EXT = isZip ? '.zip' : '.tar.gz';
const ARCHIVE_NAME = `vanta-${VERSION}-${target}${ARCHIVE_EXT}`;
const RELEASE_URL = `https://github.com/Looka-info/Venta/releases/download/${VERSION}/${ARCHIVE_NAME}`;

const PKG_ROOT = path.resolve(__dirname, '..');
const DIST_DIR = path.join(PKG_ROOT, 'dist');
const BIN_DIR = path.join(DIST_DIR, 'bin');

function log(msg) {
  console.log(`[vanta-lang] ${msg}`);
}

function ensureDir(dir) {
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir, { recursive: true });
  }
}

function findLocalBinaries() {
  const repoRoot = path.resolve(PKG_ROOT, '../..');
  const isWin = process.platform === 'win32';
  const exts = isWin ? ['.exe', ''] : [''];
  const dirs = [
    path.join(repoRoot, 'dist', `vanta-${VERSION}-${target}`, 'bin'),
    path.join(repoRoot, 'dist', `vanta-${VERSION}-${target}`),
    path.join(repoRoot, 'target', 'release'),
    path.join(repoRoot, 'target', 'debug'),
    path.join(repoRoot, 'bin'),
  ];

  let vantac = null;
  let vanta = null;

  for (const d of dirs) {
    for (const ext of exts) {
      if (!vantac) {
        if (fs.existsSync(path.join(d, `ventac${ext}`))) vantac = path.join(d, `ventac${ext}`);
        else if (fs.existsSync(path.join(d, `vantac${ext}`))) vantac = path.join(d, `vantac${ext}`);
      }
      if (!vanta) {
        if (fs.existsSync(path.join(d, `venta${ext}`))) vanta = path.join(d, `venta${ext}`);
        else if (fs.existsSync(path.join(d, `vanta${ext}`))) vanta = path.join(d, `vanta${ext}`);
      }
    }
  }

  if (vantac && vanta) {
    return { dir: path.dirname(vantac), vantac, vanta };
  }
  return null;
}

function copyRecursive(src, dest, depth = 0) {
  if (depth > 32) throw new Error(`copyRecursive: nesting too deep at ${src}`);
  const stats = fs.lstatSync(src);
  if (stats.isSymbolicLink()) return; // never copy through symlinks
  if (stats.isDirectory()) {
    ensureDir(dest);
    for (const file of fs.readdirSync(src)) {
      copyRecursive(path.join(src, file), path.join(dest, file), depth + 1);
    }
  } else {
    ensureDir(path.dirname(dest));
    fs.copyFileSync(src, dest);
  }
}

function extractArchive(archivePath, destDir, isZip) {
  const resolvedDest = path.resolve(destDir);
  ensureDir(resolvedDest);

  if (isZip) {
    const safeExtractScript = `
      $ErrorActionPreference = 'Stop'
      $zip = $env:VANTA_EXTRACT_ZIP
      $dest = $env:VANTA_EXTRACT_DEST
      Add-Type -AssemblyName System.IO.Compression.FileSystem
      $archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
      $destResolved = [System.IO.Path]::GetFullPath($dest)
      if (-not $destResolved.EndsWith([System.IO.Path]::DirectorySeparatorChar)) {
        $destResolved = $destResolved + [System.IO.Path]::DirectorySeparatorChar
      }
      foreach ($entry in $archive.Entries) {
        $target = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($destResolved, $entry.FullName))
        if (-not $target.StartsWith($destResolved, [System.StringComparison]::OrdinalIgnoreCase)) {
          $archive.Dispose()
          Write-Error "Zip Slip path traversal rejected: $($entry.FullName)"
          exit 2
        }
      }
      $archive.Dispose()
      Expand-Archive -LiteralPath $zip -DestinationPath $dest -Force
    `;

    execFileSync('powershell.exe', [
      '-NoProfile',
      '-NonInteractive',
      '-Command',
      safeExtractScript
    ], {
      stdio: 'inherit',
      env: {
        ...process.env,
        VANTA_EXTRACT_ZIP: archivePath,
        VANTA_EXTRACT_DEST: resolvedDest,
      }
    });
  } else {
    const listing = execFileSync('tar', ['-tzf', archivePath], { encoding: 'utf8' });
    for (const entry of listing.split('\n')) {
      if (entry.startsWith('/') || entry.split('/').includes('..')) {
        throw new Error(`Unsafe path in release archive: ${entry}`);
      }
    }
    const verbose = execFileSync('tar', ['-tvzf', archivePath], { encoding: 'utf8' });
    if (/^[lh]/m.test(verbose)) {
      throw new Error('Release archive contains link entries; refusing to extract');
    }
    execFileSync('tar', ['-xzf', archivePath, '-C', resolvedDest, '--strip-components=1'], { stdio: 'inherit' });
  }
}

const MAX_DOWNLOAD_BYTES = 512 * 1024 * 1024;
const MAX_REDIRECTS = 5;

async function downloadFile(url, dest, redirects = 0) {
  return new Promise((resolve, reject) => {
    if (!url.startsWith('https://')) {
      return reject(new Error(`Refusing non-HTTPS download URL: ${url}`));
    }
    const req = https.get(url, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        if (redirects >= MAX_REDIRECTS) {
          return reject(new Error('Too many download redirects'));
        }
        return resolve(downloadFile(res.headers.location, dest, redirects + 1));
      }
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`Download failed with HTTP ${res.statusCode}`));
      }
      let received = 0;
      const fileStream = fs.createWriteStream(dest);
      res.on('data', (chunk) => {
        received += chunk.length;
        if (received > MAX_DOWNLOAD_BYTES) {
          req.destroy(new Error('Download exceeds size limit'));
          fileStream.destroy();
        }
      });
      res.pipe(fileStream);
      fileStream.on('finish', () => {
        fileStream.close();
        resolve();
      });
      fileStream.on('error', reject);
    });
    req.setTimeout(60_000, () => req.destroy(new Error('Download timed out')));
    req.on('error', reject);
  });
}

function sha256File(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
}

async function main() {
  log(`Provisioning Vanta Toolchain (${VERSION}) for target: ${target}...`);

  ensureDir(DIST_DIR);
  ensureDir(BIN_DIR);

  // 1. Local repository build is opt-in only: a published package must
  // never execute binaries planted in the surrounding project tree.
  const local =
    process.env.VANTA_USE_LOCAL_BINARIES === '1' ? findLocalBinaries() : null;
  if (local) {
    log(`Found local Vanta binaries in ${local.dir}, copying...`);
    const isWin = process.platform === 'win32';
    const ext = isWin && local.vantac.endsWith('.exe') ? '.exe' : '';

    fs.copyFileSync(local.vantac, path.join(BIN_DIR, `vantac${ext}`));
    fs.copyFileSync(local.vantac, path.join(BIN_DIR, `ventac${ext}`));
    fs.copyFileSync(local.vanta, path.join(BIN_DIR, `vanta${ext}`));
    fs.copyFileSync(local.vanta, path.join(BIN_DIR, `venta${ext}`));

    if (!isWin) {
      fs.chmodSync(path.join(BIN_DIR, 'vantac'), 0o755);
      fs.chmodSync(path.join(BIN_DIR, 'ventac'), 0o755);
      fs.chmodSync(path.join(BIN_DIR, 'vanta'), 0o755);
      fs.chmodSync(path.join(BIN_DIR, 'venta'), 0o755);
    }

    const repoRoot = path.resolve(PKG_ROOT, '../..');
    const stdSrc = path.join(repoRoot, 'library', 'std');
    if (fs.existsSync(stdSrc)) {
      copyRecursive(stdSrc, path.join(DIST_DIR, 'lib', 'vanta', 'std'));
    }
    const rtSrc = path.join(repoRoot, 'runtime', 'libvanta_rt.a');
    if (fs.existsSync(rtSrc)) {
      ensureDir(path.join(DIST_DIR, 'lib', 'vanta'));
      fs.copyFileSync(rtSrc, path.join(DIST_DIR, 'lib', 'vanta', 'libvanta_rt.a'));
    }

    log(`Local binaries provisioned successfully.`);
    return;
  }

  // 2. Download from official GitHub Releases
  const tempArchive = path.join(DIST_DIR, ARCHIVE_NAME);
  log(`Downloading official release from: ${RELEASE_URL}`);

  const SUPPORTED_TARGETS = [
    'x86_64-pc-windows-msvc',
    'x86_64-unknown-linux-gnu',
    'aarch64-apple-darwin',
  ];
  if (!SUPPORTED_TARGETS.includes(target)) {
    log(`No published Vanta release for target ${target}; build from source.`);
    return;
  }

  try {
    await downloadFile(RELEASE_URL, tempArchive);
    const checksumPath = `${tempArchive}.sha256`;
    await downloadFile(`${RELEASE_URL}.sha256`, checksumPath);
    const expected = fs.readFileSync(checksumPath, 'utf8').trim().split(/\s+/)[0];
    const actual = sha256File(tempArchive);
    fs.unlinkSync(checksumPath);
    if (!expected || expected.toLowerCase() !== actual) {
      fs.unlinkSync(tempArchive);
      throw new Error('Checksum mismatch; refusing to extract release archive');
    }
    log('SHA-256 checksum verified.');
    log(`Extracting ${ARCHIVE_NAME}...`);
    extractArchive(tempArchive, DIST_DIR, isZip);
    if (isZip) {
      const extractedFolder = path.join(DIST_DIR, `vanta-${VERSION}-${target}`);
      if (fs.existsSync(extractedFolder)) {
        copyRecursive(extractedFolder, DIST_DIR);
        fs.rmSync(extractedFolder, { recursive: true, force: true });
      }
    }
    fs.unlinkSync(tempArchive);

    // Ensure permissions on POSIX
    if (process.platform !== 'win32') {
      const vantacBin = path.join(BIN_DIR, 'vantac');
      const vantaBin = path.join(BIN_DIR, 'vanta');
      if (fs.existsSync(vantacBin)) fs.chmodSync(vantacBin, 0o755);
      if (fs.existsSync(vantaBin)) fs.chmodSync(vantaBin, 0o755);
    }

    log(`Vanta toolchain provisioned successfully.`);
  } catch (err) {
    log(`Warning: Automatic download failed (${err.message}).`);
    log(`Build from source via 'cargo build --release' or install from GitHub Releases.`);
  }
}

if (require.main === module) {
  main().catch((err) => {
    console.error(`[vanta-lang] Installation warning:`, err.message);
    process.exit(0); // Do not fail npm install
  });
}

module.exports = {
  extractArchive,
  getTargetTriple,
  getBinaryNames,
  main,
};
