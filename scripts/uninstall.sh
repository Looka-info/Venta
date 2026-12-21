#!/usr/bin/env bash
set -euo pipefail

PREFIX="${HOME}/.local"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            shift 1
            ;;
        -h|--help)
            echo "Usage: $0 [--prefix <install_dir>]"
            echo "Defaults to ~/.local"
            exit 0
            ;;
        *)
            echo "Unknown option: $1"
            exit 2
            ;;
    esac
done

# Refuse dangerous prefixes: manifest entries and rm -rf below are only
# safe when PREFIX is a real, specific install directory.
if [ -z "${PREFIX}" ] || [ "${PREFIX}" = "/" ] || [ "${PREFIX}" = "${HOME}" ]; then
    echo "Error: refusing to uninstall from unsafe prefix '${PREFIX}'"
    exit 2
fi
case "${PREFIX}" in
    /*) ;;
    *)
        echo "Error: --prefix must be an absolute path"
        exit 2
        ;;
esac
PREFIX="$(cd "${PREFIX}" 2>/dev/null && pwd || echo "${PREFIX}")"

echo "=== Uninstalling Vanta from ${PREFIX} ==="

LIB_DEST="${PREFIX}/lib/vanta"
MANIFEST="${LIB_DEST}/.install_manifest.txt"

if [ -f "${MANIFEST}" ]; then
    echo "--> Removing files listed in manifest..."
    while IFS= read -r file || [ -n "$file" ]; do
        # Manifest is untrusted input: only delete paths inside PREFIX.
        case "$file" in
            "${PREFIX}"/*)
                if [ -f "$file" ] && [ ! -L "$file" ]; then
                    rm -f "$file"
                    echo "Removed $file"
                fi
                ;;
            *)
                echo "Skipping manifest entry outside prefix: $file"
                ;;
        esac
    done < "${MANIFEST}"
else
    echo "--> Removing standard Vanta installation files..."
    rm -f "${PREFIX}/bin/vantac"
    rm -f "${PREFIX}/bin/vanta"
    rm -f "${PREFIX}/bin/ventanext-gen"
    if [ ! -L "${LIB_DEST}" ]; then rm -rf "${LIB_DEST}"; fi
    if [ ! -L "${PREFIX}/share/ventanext" ]; then rm -rf "${PREFIX}/share/ventanext"; fi
fi

# Clean up empty directories (never through a symlink)
if [ ! -L "${LIB_DEST}" ]; then
    rm -rf "${LIB_DEST}"
fi
if [ ! -L "${PREFIX}/share/ventanext" ]; then
    rm -rf "${PREFIX}/share/ventanext"
fi
rmdir "${PREFIX}/share" 2>/dev/null || true
rmdir "${PREFIX}/bin" 2>/dev/null || true
rmdir "${PREFIX}/lib" 2>/dev/null || true

echo "=== Vanta successfully uninstalled ==="
