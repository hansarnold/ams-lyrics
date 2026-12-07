#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

HEADLESS=0
NO_BUILD=0
ENABLE_SERVICE=1
UNINSTALL=0
BIN_DIR="${HOME}/.local/bin"
SYSTEMD_USER_DIR="${HOME}/.config/systemd/user"
APPLICATIONS_DIR="${HOME}/.local/share/applications"
HICOLOR_DIR="${HOME}/.local/share/icons/hicolor"
ICONS_DIR="${HICOLOR_DIR}/scalable/apps"

usage() {
    cat <<'EOF'
Install ams-mpris (and optionally ams-lyrics) for the current user.

Usage:
  ./packaging/install.sh [OPTIONS]

Options:
  --headless        Install only the headless ams-mpris daemon (no GUI overlay)
  --no-build        Skip 'cargo build --release' and use existing target/release binaries
  --bin-dir <DIR>   Binary installation directory (default: ~/.local/bin)
  --no-enable       Install systemd user units without enabling/starting ams-mpris.service
  --uninstall       Remove installed binaries, systemd user units, desktop entry, and icon
  -h, --help        Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --headless)
            HEADLESS=1
            shift
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --bin-dir)
            [[ $# -ge 2 ]] || { echo "Error: --bin-dir requires a path argument" >&2; exit 1; }
            BIN_DIR="$2"
            shift 2
            ;;
        --no-enable)
            ENABLE_SERVICE=0
            shift
            ;;
        --uninstall)
            UNINSTALL=1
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

have_user_systemd() {
    command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1
}

if [[ "${UNINSTALL}" -eq 1 ]]; then
    echo "Uninstalling ams-mpris / ams-lyrics from user directories..."
    if have_user_systemd; then
        systemctl --user disable --now ams-lyrics.service >/dev/null 2>&1 || true
        systemctl --user disable --now ams-mpris.service >/dev/null 2>&1 || true
    fi
    rm -f \
        "${BIN_DIR}/ams-mpris" \
        "${BIN_DIR}/ams-lyrics" \
        "${SYSTEMD_USER_DIR}/ams-mpris.service" \
        "${SYSTEMD_USER_DIR}/ams-lyrics.service" \
        "${APPLICATIONS_DIR}/ams-lyrics.desktop" \
        "${ICONS_DIR}/ams-lyrics.svg"
    if have_user_systemd; then
        systemctl --user daemon-reload || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1 && [[ -d "${APPLICATIONS_DIR}" ]]; then
        update-desktop-database "${APPLICATIONS_DIR}" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ -d "${HICOLOR_DIR}" ]]; then
        gtk-update-icon-cache -f -t "${HICOLOR_DIR}" 2>/dev/null || true
    fi
    echo "Uninstall complete."
    exit 0
fi

cd "${REPO_ROOT}"

if [[ "${NO_BUILD}" -eq 0 ]]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "Error: 'cargo' not found in PATH. Install Rust or pass --no-build with prebuilt binaries." >&2
        exit 1
    fi
    if [[ "${HEADLESS}" -eq 1 ]]; then
        echo "Building headless ams-mpris (release)..."
        cargo build --release --no-default-features --bin ams-mpris
    else
        echo "Building ams-mpris and ams-lyrics (release)..."
        cargo build --release
    fi
fi

MPRIS_BIN="${REPO_ROOT}/target/release/ams-mpris"
LYRICS_BIN="${REPO_ROOT}/target/release/ams-lyrics"

if [[ ! -x "${MPRIS_BIN}" ]]; then
    echo "Error: binary not found at ${MPRIS_BIN}" >&2
    exit 1
fi
if [[ "${HEADLESS}" -eq 0 && ! -x "${LYRICS_BIN}" ]]; then
    echo "Error: binary not found at ${LYRICS_BIN} (pass --headless to install only ams-mpris)" >&2
    exit 1
fi

mkdir -p "${BIN_DIR}" "${SYSTEMD_USER_DIR}"

install -m 0755 "${MPRIS_BIN}" "${BIN_DIR}/ams-mpris"
echo "Installed ${BIN_DIR}/ams-mpris"

# Use %h/.local/bin in systemd unit when installing to the default ~/.local/bin path
if [[ "${BIN_DIR}" == "${HOME}/.local/bin" ]]; then
    SYSTEMD_BIN_PREFIX="%h/.local/bin"
else
    SYSTEMD_BIN_PREFIX="${BIN_DIR}"
fi

sed "s|/usr/bin/ams-mpris|${SYSTEMD_BIN_PREFIX}/ams-mpris|g" \
    "${REPO_ROOT}/systemd/ams-mpris.service" \
    > "${SYSTEMD_USER_DIR}/ams-mpris.service"
chmod 0644 "${SYSTEMD_USER_DIR}/ams-mpris.service"
echo "Installed ${SYSTEMD_USER_DIR}/ams-mpris.service"

if [[ "${HEADLESS}" -eq 0 ]]; then
    install -m 0755 "${LYRICS_BIN}" "${BIN_DIR}/ams-lyrics"
    echo "Installed ${BIN_DIR}/ams-lyrics"

    if [[ -f "${REPO_ROOT}/systemd/ams-lyrics.service" ]]; then
        sed "s|/usr/bin/ams-lyrics|${SYSTEMD_BIN_PREFIX}/ams-lyrics|g" \
            "${REPO_ROOT}/systemd/ams-lyrics.service" \
            > "${SYSTEMD_USER_DIR}/ams-lyrics.service"
        chmod 0644 "${SYSTEMD_USER_DIR}/ams-lyrics.service"
        echo "Installed ${SYSTEMD_USER_DIR}/ams-lyrics.service (optional, not enabled by default)"
    fi

    mkdir -p "${APPLICATIONS_DIR}"
    sed "s|^Exec=ams-lyrics|Exec=${BIN_DIR}/ams-lyrics|g" \
        "${REPO_ROOT}/packaging/ams-lyrics.desktop" \
        > "${APPLICATIONS_DIR}/ams-lyrics.desktop"
    chmod 0644 "${APPLICATIONS_DIR}/ams-lyrics.desktop"
    echo "Installed ${APPLICATIONS_DIR}/ams-lyrics.desktop"

    mkdir -p "${ICONS_DIR}"
    install -m 0644 "${REPO_ROOT}/packaging/icons/ams-lyrics.svg" "${ICONS_DIR}/ams-lyrics.svg"
    echo "Installed ${ICONS_DIR}/ams-lyrics.svg"

    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "${APPLICATIONS_DIR}" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -f -t "${HICOLOR_DIR}" 2>/dev/null || true
    fi
fi

if [[ "${ENABLE_SERVICE}" -eq 1 ]]; then
    if have_user_systemd; then
        systemctl --user daemon-reload
        systemctl --user enable --now ams-mpris.service
        systemctl --user restart ams-mpris.service
        echo "Enabled and started ams-mpris.service."
    else
        echo "Note: systemd user session is not active; skipped 'systemctl --user enable --now ams-mpris.service'."
        echo "Run manually once logged into a user session:"
        echo "  systemctl --user daemon-reload && systemctl --user enable --now ams-mpris.service"
    fi
else
    echo "Skipped enabling ams-mpris.service (--no-enable). To enable later:"
    echo "  systemctl --user daemon-reload && systemctl --user enable --now ams-mpris.service"
fi

case ":${PATH}:" in
    *":${BIN_DIR}:"*) ;;
    *)
        echo "Note: ${BIN_DIR} is not currently in your PATH."
        echo "Add 'export PATH=\"${BIN_DIR}:\$PATH\"' to your shell profile."
        ;;
esac

echo "Installation complete."
