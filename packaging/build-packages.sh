#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

TARGETS=()
HEADLESS=0
USE_ZIGBUILD=1
FORMATS="deb,rpm,tarball"
OUT_DIR="${REPO_ROOT}/dist"

usage() {
    cat <<'EOF'
Build multi-platform Linux packages (.deb, .rpm, .tar.gz) using cargo-zigbuild.

Usage:
  ./packaging/build-packages.sh [OPTIONS]

Options:
  --target <TRIPLE>   Target triple, optionally with glibc version suffix (repeatable).
                      Examples:
                        x86_64-unknown-linux-gnu.2.17 (default)
                        aarch64-unknown-linux-gnu.2.17
  --all-targets       Build for both x86_64-unknown-linux-gnu.2.17 and
                      aarch64-unknown-linux-gnu.2.17
  --headless          Build headless ams-mpris only (--no-default-features)
  --formats <LIST>    Comma-separated subset of: deb,rpm,tarball (default: deb,rpm,tarball)
  --out-dir <DIR>     Output directory for built packages (default: ./dist)
  --no-zigbuild       Use standard 'cargo build --release' instead of 'cargo zigbuild'
  -h, --help          Show this help message

Environment:
  PKG_CONFIG_PATH                       Override pkg-config search path for libdbus-1
  PKG_CONFIG_PATH_<TARGET_TRIPLE>       Per-target pkg-config override (dashes replaced by _)
                                        e.g. PKG_CONFIG_PATH_AARCH64_UNKNOWN_LINUX_GNU
  PKG_CONFIG_SYSROOT_DIR                Optional sysroot prefix for cross-compilation
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target)
            [[ $# -ge 2 ]] || { echo "Error: --target requires a value" >&2; exit 1; }
            TARGETS+=("$2")
            shift 2
            ;;
        --all-targets)
            TARGETS=(
                "x86_64-unknown-linux-gnu.2.17"
                "aarch64-unknown-linux-gnu.2.17"
            )
            shift
            ;;
        --headless)
            HEADLESS=1
            shift
            ;;
        --formats)
            [[ $# -ge 2 ]] || { echo "Error: --formats requires a value" >&2; exit 1; }
            FORMATS="$2"
            shift 2
            ;;
        --out-dir)
            [[ $# -ge 2 ]] || { echo "Error: --out-dir requires a value" >&2; exit 1; }
            OUT_DIR="$2"
            shift 2
            ;;
        --no-zigbuild)
            USE_ZIGBUILD=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Error: unknown option '$1'" >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [[ "${#TARGETS[@]}" -eq 0 ]]; then
    TARGETS=("x86_64-unknown-linux-gnu.2.17")
fi

want_format() {
    local fmt="$1"
    [[ ",${FORMATS}," == *",${fmt},"* ]]
}

require_cmd() {
    local cmd="$1"
    local hint="$2"
    if ! command -v "${cmd}" >/dev/null 2>&1; then
        echo "Error: required tool '${cmd}' not found in PATH. ${hint}" >&2
        exit 1
    fi
}

require_cmd cargo "Install Rust via https://rustup.rs"
require_cmd pkg-config "Install pkg-config from your system package manager."

if [[ "${USE_ZIGBUILD}" -eq 1 ]]; then
    require_cmd zig "Install Zig (https://ziglang.org/download/) for cargo-zigbuild."
    require_cmd cargo-zigbuild "Install with: cargo install cargo-zigbuild"
fi
if want_format deb; then
    require_cmd cargo-deb "Install with: cargo install cargo-deb"
fi
if want_format rpm; then
    require_cmd cargo-generate-rpm "Install with: cargo install cargo-generate-rpm"
fi

cd "${REPO_ROOT}"

PKG_VERSION="$(awk -F'"' '/^version[[:space:]]*=/ { print $2; exit }' Cargo.toml)"
if [[ -z "${PKG_VERSION}" ]]; then
    echo "Error: failed to read package version from Cargo.toml" >&2
    exit 1
fi

mkdir -p "${OUT_DIR}"

resolve_target_meta() {
    local base_target="$1"
    case "${base_target}" in
        x86_64-unknown-linux-gnu)
            MULTIARCH_DIR="x86_64-linux-gnu"
            DEB_ARCH="amd64"
            RPM_ARCH="x86_64"
            ;;
        aarch64-unknown-linux-gnu)
            MULTIARCH_DIR="aarch64-linux-gnu"
            DEB_ARCH="arm64"
            RPM_ARCH="aarch64"
            ;;
        armv7-unknown-linux-gnueabihf)
            MULTIARCH_DIR="arm-linux-gnueabihf"
            DEB_ARCH="armhf"
            RPM_ARCH="armv7hl"
            ;;
        *)
            echo "Error: unsupported Linux target '${base_target}'" >&2
            exit 1
            ;;
    esac
}

configure_pkg_config() {
    local base_target="$1"
    local multiarch_dir="$2"
    local deb_arch="$3"

    local target_env_key="PKG_CONFIG_PATH_$(echo "${base_target}" | tr '[:lower:]-' '[:upper:]_')"
    local resolved_path=""

    if [[ -n "${!target_env_key:-}" ]]; then
        resolved_path="${!target_env_key}"
    elif [[ -n "${PKG_CONFIG_PATH:-}" ]]; then
        resolved_path="${PKG_CONFIG_PATH}"
    elif [[ -d "/usr/lib/${multiarch_dir}/pkgconfig" ]]; then
        resolved_path="/usr/lib/${multiarch_dir}/pkgconfig:/usr/share/pkgconfig"
    elif [[ -d "/usr/lib64/pkgconfig" && "$(uname -m)" == "${RPM_ARCH}" ]]; then
        resolved_path="/usr/lib64/pkgconfig:/usr/share/pkgconfig"
    else
        resolved_path="/usr/lib/${multiarch_dir}/pkgconfig:/usr/share/pkgconfig"
    fi

    TARGET_PKG_CONFIG_PATH="${resolved_path}"

    if ! PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH="${TARGET_PKG_CONFIG_PATH}" pkg-config --exists dbus-1; then
        cat >&2 <<EOF
Error: pkg-config could not locate 'dbus-1' for target '${base_target}'.
  Checked PKG_CONFIG_PATH=${TARGET_PKG_CONFIG_PATH}

To cross-compile for ${base_target}, install the target libdbus development files:
  Debian/Ubuntu (${deb_arch}):
    sudo dpkg --add-architecture ${deb_arch}
    sudo apt-get update && sudo apt-get install -y libdbus-1-dev:${deb_arch}
Or provide a custom sysroot/pkgconfig path via:
  PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=/path/to/${multiarch_dir}/pkgconfig ./packaging/build-packages.sh --target ${TARGET}
EOF
        exit 1
    fi
}

build_tarball() {
    local base_target="$1"
    local bin_dir="target/${base_target}/release"
    local pkg_name="ams-mpris"
    if [[ "${HEADLESS}" -eq 1 ]]; then
        pkg_name="ams-mpris-headless"
    fi

    local stage_name="${pkg_name}-${PKG_VERSION}-${base_target}"
    local tmp_dir
    tmp_dir="$(mktemp -d)"
    local stage_dir="${tmp_dir}/${stage_name}"

    mkdir -p "${stage_dir}/bin" "${stage_dir}/lib/systemd/user"
    install -m 0755 "${bin_dir}/ams-mpris" "${stage_dir}/bin/ams-mpris"
    install -m 0644 "${REPO_ROOT}/systemd/ams-mpris.service" "${stage_dir}/lib/systemd/user/ams-mpris.service"
    install -m 0644 "${REPO_ROOT}/LICENSE" "${stage_dir}/LICENSE"
    install -m 0644 "${REPO_ROOT}/README.md" "${stage_dir}/README.md"

    if [[ "${HEADLESS}" -eq 0 ]]; then
        install -m 0755 "${bin_dir}/ams-lyrics" "${stage_dir}/bin/ams-lyrics"
        if [[ -f "${REPO_ROOT}/systemd/ams-lyrics.service" ]]; then
            install -m 0644 "${REPO_ROOT}/systemd/ams-lyrics.service" "${stage_dir}/lib/systemd/user/ams-lyrics.service"
        fi
        mkdir -p "${stage_dir}/share/applications" "${stage_dir}/share/icons/hicolor/scalable/apps"
        install -m 0644 "${REPO_ROOT}/packaging/ams-lyrics.desktop" "${stage_dir}/share/applications/ams-lyrics.desktop"
        install -m 0644 "${REPO_ROOT}/packaging/icons/ams-lyrics.svg" "${stage_dir}/share/icons/hicolor/scalable/apps/ams-lyrics.svg"
    fi

    local archive_path="${OUT_DIR}/${stage_name}.tar.gz"
    tar -C "${tmp_dir}" -czf "${archive_path}" "${stage_name}"
    rm -rf "${tmp_dir}"
    echo "Created ${archive_path}"
}

for TARGET in "${TARGETS[@]}"; do
    BASE_TARGET="${TARGET%%.*}"
    resolve_target_meta "${BASE_TARGET}"
    configure_pkg_config "${BASE_TARGET}" "${MULTIARCH_DIR}" "${DEB_ARCH}"

    echo "==> Building ${TARGET} (headless=${HEADLESS}, pkg-config=${TARGET_PKG_CONFIG_PATH})"

    BUILD_ARGS=(--release)
    if [[ "${USE_ZIGBUILD}" -eq 1 ]]; then
        BUILD_CMD=(cargo zigbuild)
        BUILD_ARGS+=(--target "${TARGET}")
    else
        BUILD_CMD=(cargo build)
        BUILD_ARGS+=(--target "${BASE_TARGET}")
    fi

    if [[ "${HEADLESS}" -eq 1 ]]; then
        BUILD_ARGS+=(--no-default-features --bin ams-mpris)
    fi

    PKG_CONFIG_ALLOW_CROSS=1 \
    PKG_CONFIG_PATH="${TARGET_PKG_CONFIG_PATH}" \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
        "${BUILD_CMD[@]}" "${BUILD_ARGS[@]}"

    if want_format deb; then
        echo "==> Packaging .deb for ${BASE_TARGET} (${DEB_ARCH})"
        DEB_ARGS=(--no-build --no-strip --target "${BASE_TARGET}" --output "${OUT_DIR}")
        if [[ "${HEADLESS}" -eq 1 ]]; then
            DEB_ARGS+=(--variant headless)
        fi
        cargo deb "${DEB_ARGS[@]}"
    fi

    if want_format rpm; then
        echo "==> Packaging .rpm for ${BASE_TARGET} (${RPM_ARCH})"
        RPM_ARGS=(--target "${BASE_TARGET}" --arch "${RPM_ARCH}" --auto-req no --output "${OUT_DIR}")
        if [[ "${HEADLESS}" -eq 1 ]]; then
            RPM_ARGS+=(--variant headless)
        fi
        cargo generate-rpm "${RPM_ARGS[@]}"
    fi

    if want_format tarball; then
        echo "==> Packaging .tar.gz for ${BASE_TARGET}"
        build_tarball "${BASE_TARGET}"
    fi
done

if command -v sha256sum >/dev/null 2>&1; then
    (
        cd "${OUT_DIR}"
        shopt -s nullglob
        artifacts=(*.deb *.rpm *.tar.gz)
        if [[ "${#artifacts[@]}" -gt 0 ]]; then
            sha256sum "${artifacts[@]}" > SHA256SUMS.txt
            echo "==> Wrote ${OUT_DIR}/SHA256SUMS.txt"
        fi
    )
fi

echo "Done! Artifacts written to ${OUT_DIR}:"
ls -lh "${OUT_DIR}"
