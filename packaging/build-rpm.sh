#!/usr/bin/env bash
set -euo pipefail

OFFLINE=0
SKIP_BUILD=0

for arg in "$@"; do
    case "$arg" in
        --offline)
            OFFLINE=1
            ;;
        --skip-build)
            SKIP_BUILD=1
            ;;
        -h|--help)
            cat <<'EOF'
Usage: packaging/build-rpm.sh [--offline] [--skip-build]

Options:
  --offline     Pass --offline to cargo build
  --skip-build  Reuse existing target/release/EchoPlayer without running cargo build

Environment:
  PKG_RELEASE   RPM release number (default: 1)
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
PKG_RELEASE="${PKG_RELEASE:-1}"

CRATE_VERSION="$(awk '
    /^\[package\]$/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && $1 == "version" {
        gsub(/"/, "", $3)
        print $3
        exit
    }
' "$ROOT_DIR/Cargo.toml")"

if [[ -z "$CRATE_VERSION" ]]; then
    echo "Failed to read package version from Cargo.toml" >&2
    exit 1
fi

RPM_VERSION="${CRATE_VERSION//-/\~}"

if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "rpmbuild is required but not installed." >&2
    exit 1
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
    BUILD_ARGS=(build --release --locked)
    if [[ "$OFFLINE" -eq 1 ]]; then
        BUILD_ARGS+=(--offline)
    fi
    (cd "$ROOT_DIR" && cargo "${BUILD_ARGS[@]}")
fi

BINARY_PATH="$ROOT_DIR/target/release/EchoPlayer"
if [[ ! -x "$BINARY_PATH" ]]; then
    echo "Missing release binary at $BINARY_PATH" >&2
    exit 1
fi

RPM_TOPDIR="$ROOT_DIR/target/rpmbuild"
RPM_OUT_DIR="$ROOT_DIR/target/rpm"

rm -rf "$RPM_TOPDIR" "$RPM_OUT_DIR"
mkdir -p "$RPM_TOPDIR"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,tmp} "$RPM_OUT_DIR"

rpmbuild -bb \
    --define "_topdir $RPM_TOPDIR" \
    --define "_tmppath $RPM_TOPDIR/tmp" \
    --define "project_root $ROOT_DIR" \
    --define "pkg_version $RPM_VERSION" \
    --define "pkg_release $PKG_RELEASE" \
    "$ROOT_DIR/packaging/rpm/echoplayer.spec"

shopt -s nullglob
RPMS=("$RPM_TOPDIR"/RPMS/*/*.rpm)
if [[ "${#RPMS[@]}" -eq 0 ]]; then
    echo "No RPM files produced under $RPM_TOPDIR/RPMS" >&2
    exit 1
fi

cp -f "${RPMS[@]}" "$RPM_OUT_DIR/"
for rpm_file in "$RPM_OUT_DIR"/*.rpm; do
    echo "Built RPM: $rpm_file"
done
