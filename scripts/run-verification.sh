#!/bin/sh
set -eu

require_tool() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf '%s is required. See docs/verification/README.md\n' "$1" >&2
        exit 127
    fi
}

run_check() {
    case "$1" in
        kani|kani-mapping|kani-buddy)
            require_tool cargo-kani
            case "$1" in
                kani) package=kani-ring ;;
                *) package=$1 ;;
            esac
            cargo kani -p "$package"
            ;;
        lean-check)
            require_tool lake
            (cd verification/lean && lake build)
            ;;
        verus-check)
            require_tool verus
            verus --crate-type lib verification/verus/Allocator.rs
            verus --crate-type lib verification/verus/Mapping.rs
            ;;
        *)
            printf 'Unknown verification target: %s\n' "$1" >&2
            exit 2
            ;;
    esac
}

if [ "$1" = verify ]; then
    for check in kani kani-mapping kani-buddy lean-check verus-check; do
        run_check "$check"
    done
else
    run_check "$1"
fi
