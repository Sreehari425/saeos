#!/usr/bin/env bash
# Add the debug SSH forward to the runner's existing QEMU user network.
set -euo pipefail

runner=$1
shift
args=("$@")
forward='hostfwd=tcp:127.0.0.1:2222-:22'
has_network=false
managed=false

for ((i = 1; i + 1 < ${#args[@]}; i++)); do
    case "${args[i]}" in
        -nic|-netdev|-net)
            has_network=true
            i=$((i + 1))
            case "${args[i]}" in
                user|user,*)
                    if [[ "$managed" == false ]]; then
                        managed=true
                        if [[ ! ",${args[i]}," =~ ,hostfwd=tcp:[^,]*-([0-9.]+)?:22, ]]; then
                            args[i]+=",$forward"
                        fi
                    fi
                    ;;
            esac
            ;;
    esac
done

if [[ "$has_network" == false ]]; then
    args+=(-nic "user,model=e1000,$forward")
fi

exec "$runner" "${args[@]}"
