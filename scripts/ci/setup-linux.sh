#!/usr/bin/env bash
set -euo pipefail

readonly usage="usage: $0 [--list] {build|build-no-gstreamer|oracle|ecosystem|fonts|display|release}"

list_only=false
if [[ ${1:-} == "--list" ]]; then
    list_only=true
    shift
fi

readonly profile=${1:-}
if [[ -z $profile || $# -ne 1 ]]; then
    echo "$usage" >&2
    exit 2
fi

readonly -a build_packages=(
    build-essential
    git
    pkg-config
    cmake
    m4
    # makeinfo builds the shipped manuals; install-info generates info/dir.
    texinfo
    install-info
    libssl-dev
    fontconfig
    fonts-noto-core
    libfontconfig1-dev
    libfreetype-dev
    # neomacs-layout-engine's GNU CJK metric test (linux only) links libcairo to
    # reproduce GNU's ftcr backend (ftcrfont.c); the -dev package provides libcairo.so.
    libcairo2-dev
    libncurses-dev
    libglib2.0-dev
    libunwind-dev
    libxkbcommon-dev
    libxkbcommon-x11-dev
    libwayland-dev
    wayland-protocols
    libxcb1-dev
    libxfixes3
    libxrandr-dev
    libxinerama-dev
    libxi-dev
    libxcursor-dev
    mesa-vulkan-drivers
    libvulkan-dev
    libdbus-1-dev
    libsystemd-dev
    libsqlite3-dev
    libxml2-dev
    liblcms2-dev
    gnutls-bin
    libgnutls28-dev
    zlib1g-dev
    # The workspace test archive links with mold; it is a drop-in ELF linker
    # and is faster than lld for the many test binaries this repo links.
    mold
)

readonly -a video_backend_packages=(
    libgstreamer1.0-dev
    libgstreamer-plugins-base1.0-dev
)

# Fonts the layout-engine, renderer and GUI tests resolve through the system
# fontconfig.  They are the environment contract of those tests, not build
# inputs: char_width_dejavu_* names DejaVu, the face-realization tests name
# Noto Sans (Mono), and the CJK families (gb2312 candidate queries, double-
# width metrics, offscreen CJK glyph runs) need a wide CJK face; without one
# every fallback collapses to the primary font's .notdef advance.
readonly -a font_packages=(
    fonts-noto-core
    fonts-dejavu-core
    fonts-ubuntu
    fonts-noto-cjk
)

readonly -a gnu_runtime_packages=(
    libgtk-3-0t64
    libjansson4
    libharfbuzz0b
    libtree-sitter0
    libsqlite3-0
    libgnutls30t64
    libgdk-pixbuf-2.0-0
    libgif7
    libjpeg8
    libpng16-16t64
    libtiff6
    libxpm4
    libxft2
    libotf1
)
declare -a profile_packages=()
declare -a required_commands=()
requires_emacs=false
requires_libfaketime=false
requires_nerd_font=false
requires_gstreamer=true
case "$profile" in
    build)
        # The archived core shard suite (nextest-shards.yml with
        # LINUX_PROFILE=build) runs the whole neovm-core package, including
        # the D-Bus rows, which spawn their own private `dbus-daemon`
        # (crates/neovm-core moved_system dbusbind tests).  libdbus-1-dev in
        # build_packages supplies only the client library and headers; the
        # daemon package itself must be present or those rows fail loudly at
        # PrivateBus::start instead of skipping.  The ecosystem profile
        # already lists dbus for the window-system tests.
        profile_packages=(dbus)
        ;;
    build-no-gstreamer)
        profile_packages=(dbus)
        requires_gstreamer=false
        ;;
    # GNU Emacs is NOT an apt package here: every GNU-vs-Neomacs comparison
    # runs against the pinned build downloaded by
    # .github/actions/download-test-assets (not an apt emacs-nox version skew).
    oracle)
        profile_packages=("${gnu_runtime_packages[@]}" libfaketime)
        requires_emacs=false
        requires_libfaketime=true
        ;;
    ecosystem)
        profile_packages=(
            "${gnu_runtime_packages[@]}"
            ca-certificates
            curl
            gnupg
            libfaketime
            xvfb
            # Rich 120 Hz software-Vulkan budgets require the fixed capacity proxy.
            glmark2
            xauth
            x11-utils
            x11-xkb-utils
            xdotool
            # native_frame_focus::ime binds F13 with xmodmap for the X server's
            # lifetime. xmodmap ships in x11-xserver-utils, not x11-xkb-utils.
            x11-xserver-utils
            wmctrl
            kwin-x11
            # KWin's decoration plugin.  Without one KWin loads neither
            # org.kde.breeze nor aurorae's Plastik fallback (org.kde.plasma.core
            # is absent), so it never publishes _NET_FRAME_EXTENTS -- the
            # property the issue-582 GNU fullscreen oracle reads to measure the
            # GTK3 GNU window's decorated outer edge.  Neomacs's own windows
            # are undecorated, which is why only the GNU arm failed.
            kwin-style-breeze
            dbus
            imagemagick
            ripgrep
            weston
            sway
            wtype
            grim
            # native_frame_focus::ime drives a real fcitx5 session through the
            # XIM entry point; pinyin and the unicode addon are the two inputs
            # it sends, and fcitx5-remote is how the test switches between them.
            fcitx5
            fcitx5-chinese-addons
            fcitx5-modules
            "${font_packages[@]}"
        )
        required_commands=(glmark2 timeout xvfb-run gpg rg Xvfb xauth xdpyinfo xprop xwininfo xkbcomp xdotool xmodmap wmctrl kwin_x11 dbus-run-session fc-match import weston sway wtype grim fcitx5)
        requires_emacs=true
        requires_libfaketime=true
        requires_nerd_font=true
        ;;
    # Jobs that run the font-sensitive Rust tests (the display stack shards)
    # but need no window system of their own.
    fonts)
        profile_packages=("${font_packages[@]}")
        required_commands=(fc-match)
        requires_nerd_font=true
        ;;
    display)
        profile_packages=(ca-certificates curl)
        requires_nerd_font=true
        ;;
    release)
        # Runtime libraries come from scripts/lib/linux-dlopen-runtime.sh.
        # The AppImage packager resolves the bundle column with ldconfig and
        # fails if one of those is missing. Host-column libraries are not
        # copied into the image; they are installed here so the runner can
        # still open them (issue #980). libxfixes3 is already in
        # build_packages, and the final apt list keeps one copy.
        repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
        # shellcheck source=./scripts/lib/linux-dlopen-runtime.sh
        source "$repo_root/scripts/lib/linux-dlopen-runtime.sh"
        profile_packages=(
            rpm
            binutils
            cpio
            file
            dpkg-dev
        )
        while IFS= read -r pkg; do
            profile_packages+=("$pkg")
        done < <(linux_dlopen_setup_linux_runtime_packages)
        required_commands=(rpm objdump cpio file dpkg-shlibdeps)
        ;;
    *)
        echo "unknown profile: $profile" >&2
        echo "$usage" >&2
        exit 2
        ;;
esac

# Most products declare `video`, so the GStreamer development files are part
# of every profile except the explicit no-GStreamer capability build.
# build_packages and the generated release list both name libxfixes3.
# apt would accept the repeat; the printed list should not.
declare -a packages=()
append_unique() {
    local pkg existing found
    for pkg in "$@"; do
        found=0
        if ((${#packages[@]})); then
            for existing in "${packages[@]}"; do
                if [[ $existing == "$pkg" ]]; then
                    found=1
                    break
                fi
            done
        fi
        if ((found == 0)); then
            packages+=("$pkg")
        fi
    done
}
append_unique "${build_packages[@]}" "${profile_packages[@]}"
if $requires_gstreamer; then
    append_unique "${video_backend_packages[@]}"
fi
if $list_only; then
    printf '%s\n' "${packages[@]}"
    exit 0
fi

if [[ $(uname -s) != "Linux" ]] || ! command -v apt-get >/dev/null 2>&1; then
    echo "setup-linux.sh requires an apt-based Linux runner" >&2
    exit 1
fi

sudo apt-get update
sudo apt-get install -y --no-install-recommends "${packages[@]}"

if $requires_nerd_font; then
    readonly nerd_font_url="https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.4.0/patched-fonts/JetBrainsMono/Ligatures/Regular/JetBrainsMonoNerdFont-Regular.ttf"
    readonly nerd_font_sha256="0ec29a68b539ece7078fc714cebff0c0accb2f4948f8f7963d9f5e86633b12d9"
    nerd_font_tmp="$(mktemp)"
    readonly nerd_font_tmp
    readonly nerd_font_dir="/usr/local/share/fonts/neomacs"
    trap 'rm -f "$nerd_font_tmp"' EXIT

    curl \
        --fail \
        --location \
        --retry 5 \
        --retry-all-errors \
        --retry-delay 2 \
        --connect-timeout 20 \
        --output "$nerd_font_tmp" \
        "$nerd_font_url"
    printf '%s  %s\n' "$nerd_font_sha256" "$nerd_font_tmp" | sha256sum --check --status -
    sudo install -D -m 0644 "$nerd_font_tmp" \
        "$nerd_font_dir/JetBrainsMonoNerdFont-Regular.ttf"
    fc-cache -f "$nerd_font_dir"

    if ! fc-match --format='%{family}\n' 'JetBrainsMono Nerd Font:charset=f48a' |
        grep -Fq 'JetBrainsMono Nerd Font'; then
        echo "JetBrainsMono Nerd Font U+F48A coverage is unavailable" >&2
        exit 1
    fi
fi

# Fail at the environment seam instead of silently compiling out optional
# primitives and discovering the mismatch much later in an oracle test.
pkg-config --modversion lcms2
if $requires_gstreamer; then
    pkg-config --modversion gstreamer-1.0
fi
makeinfo --version >/dev/null
install-info --version >/dev/null

if $requires_emacs; then
    if [[ -z ${NEOMACS_MELPA_ORACLE_EMACS:-} ]]; then
        echo "setup-linux.sh $profile requires NEOMACS_MELPA_ORACLE_EMACS" >&2
        exit 1
    fi
    readonly gnu_emacs="$NEOMACS_MELPA_ORACLE_EMACS"
    gnu_root="$(cd "$(dirname "$gnu_emacs")/.." && pwd)"
    readonly gnu_root
    env \
        "EMACSDATA=$gnu_root/etc" \
        "EMACSDOC=$gnu_root/etc" \
        "EMACSPATH=$gnu_root/lib-src" \
        "EMACSLOADPATH=$gnu_root/lisp" \
        "$gnu_emacs" --batch --quick --eval '(kill-emacs 0)'
fi
if $requires_libfaketime; then
    dpkg -L libfaketime | grep -q '/libfaketime\.so\.1$'
fi

for program in "${required_commands[@]}"; do
    command -v "$program" >/dev/null
done
