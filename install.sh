#!/bin/sh
# Install the precompiled Linux beta from the public GitHub release.
set -eu

main() {
    release=v0.1.0-beta.1
    repository=Anujbr00/One-Memory
    prefix=${HOME:?HOME must be set}/.local
    case "${1-}" in
        --prefix) [ "$#" -eq 2 ] || { echo "Usage: sh install.sh [--prefix DIR]" >&2; return 1; }; prefix=$2 ;;
        "") ;;
        *) echo "Usage: sh install.sh [--prefix DIR]" >&2; return 1 ;;
    esac
    case "$prefix" in /*) ;; *) echo "The install prefix must be absolute." >&2; return 1 ;; esac
    [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || {
        echo "This beta binary requires Linux x86_64. See the README for building from source." >&2
        return 1
    }
    for command in curl sha256sum tar mktemp install mv awk chmod mkdir rm; do
        command -v "$command" >/dev/null 2>&1 || { echo "Install $command first." >&2; return 1; }
    done
    temporary=$(mktemp -d)
    staged=
    trap 'rm -rf "$temporary"; if [ -n "$staged" ]; then rm -f "$staged"; fi' EXIT
    trap 'exit 1' HUP INT TERM
    archive=memoryd-0.1.0-beta.1-linux-x86_64.tar.gz
    echo "Downloading One Memory $release…"
    download="https://github.com/$repository/releases/download/$release"
    curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --retry 2 --connect-timeout 15 --max-time 300 "$download/$archive" --output "$temporary/$archive"
    curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --retry 2 --connect-timeout 15 --max-time 60 "$download/SHA256SUMS" --output "$temporary/SHA256SUMS"
    # Verify only this asset. Never interpret arbitrary filenames from the manifest.
    expected=$(awk -v file="$archive" '$2 == file {print $1}' "$temporary/SHA256SUMS")
    [ "${#expected}" -eq 64 ] || { echo "Missing or invalid checksum." >&2; return 1; }
    case "$expected" in *[!0-9a-fA-F]*) echo "Invalid checksum." >&2; return 1 ;; esac
    (cd "$temporary" && printf '%s  %s\n' "$expected" "$archive" | sha256sum -c -)
    tar -xzf "$temporary/$archive" -O "memoryd-0.1.0-beta.1-linux-x86_64/memoryd" > "$temporary/memoryd"
    chmod 755 "$temporary/memoryd"
    "$temporary/memoryd" --version || {
        echo "The beta needs glibc 2.39+ and libgcc. Build from source on older systems." >&2
        return 1
    }
    mkdir -p "$prefix/bin"
    staged=$(mktemp "$prefix/bin/.memoryd-install.XXXXXX")
    install -m 755 "$temporary/memoryd" "$staged"
    mv -f "$staged" "$prefix/bin/memoryd"
    staged=
    printf '\nInstalled to %s/bin/memoryd\n' "$prefix"
    case ":$PATH:" in
        *":$prefix/bin:"*) ;;
        *) printf 'Add %s/bin to your shell PATH to use the memoryd command.\n' "$prefix" ;;
    esac
    printf '\nNext, run memoryd init and review ~/.config/memoryd/config.toml.\nThen run memoryd sync and memoryd web.\n'
}
main "$@"
