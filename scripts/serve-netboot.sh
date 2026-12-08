#!/usr/bin/env bash
# Serve published boot files to a single PXE client on the bench LAN.
set -euo pipefail

if [[ $# -lt 5 || $# -gt 6 || -z "$1" || -z "$2" || -z "$3" || -z "$4" ]]; then
    echo 'usage: make netboot-serve NETBOOT_IFACE=<interface> NETBOOT_NETWORK=<IPv4 network> NETBOOT_MAC=<client MAC> [BOOT_TYPE=bios|uefi] [NETBOOT_HTTP_PORT=8090]' >&2
    exit 2
fi
root=$(realpath -m -- "$1")
interface=$2
network=$3
mac=$4
http_port=$5
boot_type=${6:-bios}

case $boot_type in
    bios) published="$root/boot/grub/grub.cfg" ;;
    uefi) published="$root/uefi/boot.ipxe" ;;
    *) echo "netboot-serve: unknown boot type '$boot_type'" >&2; exit 2 ;;
esac
if [[ ! -r "$published" || ( "$boot_type" == bios && ! -r "$root/boot/grub/i386-pc/core.0" ) ]]; then
    echo "netboot-serve: no published $boot_type build in $root (run make netboot BOOT_TYPE=$boot_type)" >&2
    exit 1
fi
if [[ ! "$network" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ || ! "$mac" =~ ^([[:xdigit:]]{2}:){5}[[:xdigit:]]{2}$ ]]; then
    echo 'netboot-serve: supply an IPv4 network address and a colon-separated client MAC' >&2
    exit 2
fi
if [[ ! "$http_port" =~ ^[0-9]{4,5}$ ]] || ((10#$http_port < 1024 || 10#$http_port > 65535)); then
    echo 'netboot-serve: NETBOOT_HTTP_PORT must be between 1024 and 65535' >&2
    exit 2
fi
if ! dnsmasq=$(command -v dnsmasq) || ! python=$(command -v python3) || ! drop_privileges=$(command -v setpriv); then
    echo 'netboot-serve: dnsmasq, python3, and setpriv are required (run inside nix develop)' >&2
    exit 1
fi

server_ip=$(ip -4 -o route show dev "$interface" proto kernel scope link | awk -v network="$network" '
    { split($1, subnet, "/") }
    subnet[1] == network {
        for (i = 2; i < NF; i++)
            if ($i == "src") { print $(i + 1); exit }
    }
')
if [[ ! "$server_ip" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]]; then
    echo "netboot-serve: no IPv4 address on $interface for network $network" >&2
    exit 1
fi
bootfile=$("$(dirname "$0")/make-netboot-loader.sh" "$root" "$server_ip" "$http_port" "$boot_type")
if [[ "$boot_type" == uefi ]]; then
    # Some x86-64 UEFI firmware reports 9 instead of 7. Option 175 identifies
    # an already-running iPXE client so it can get the script without a loop.
    # Ignore non-UEFI architectures so legacy BIOS PXE ROMs do not receive an
    # empty Option 43 proxy reply (PXE-E76).
    pxe_args=(
        --dhcp-match=set:uefi_x64,option:client-arch,7
        --dhcp-match=set:uefi_x64,option:client-arch,9
        --dhcp-ignore=tag:!uefi_x64
        --dhcp-match=set:ipxe,175
    )
    for architecture in 7 9; do
        pxe_args+=("--pxe-service=tag:saeos,tag:!ipxe,$architecture,SaeOS,$bootfile"
                  "--pxe-service=tag:saeos,tag:ipxe,$architecture,SaeOS,${bootfile%/*}/autoexec.ipxe")
    done
else
    pxe_args=("--pxe-service=tag:saeos,x86PC,SaeOS,$bootfile")
fi
printf 'netboot-serve: offering %s from %s\n' "$bootfile" "$server_ip"

# dnsmasq shuts down on SIGTERM in foreground mode. Handle Ctrl-C on the
# command side of sudo so this also works when sudo allocates a terminal.
# Both servers run as the build user after privileged setup.
exec sudo -- "$BASH" -c '
    uid=$1 gid=$2 drop_privileges=$3 python=$4 address=$5 port=$6 root=$7
    shift 7
    servers=()
    cleanup() {
        trap "" INT TERM
        if ((${#servers[@]})); then
            kill -TERM "${servers[@]}" 2>/dev/null || true
            wait "${servers[@]}" 2>/dev/null || true
        fi
    }
    trap cleanup EXIT
    trap "exit 0" INT
    trap "exit 143" TERM

    coproc PXE_HTTP {
        exec "$drop_privileges" --reuid="$uid" --regid="$gid" --init-groups \
            "$python" -u -m http.server "$port" --bind "$address" --directory "$root"
    }
    servers+=("$!")
    if [[ -z "${PXE_HTTP[0]:-}" ]] || ! IFS= read -r ready <&"${PXE_HTTP[0]}"; then
        echo "netboot-serve: could not start the HTTP server" >&2
        exit 1
    fi
    printf "%s\n" "$ready"

    "$@" &
    servers+=("$!")
    wait -n "${servers[@]}"
' netboot-serve "$(id -u)" "$(id -g)" "$drop_privileges" "$python" "$server_ip" "$http_port" "$root" \
    "$dnsmasq" --keep-in-foreground --conf-file=/dev/null --pid-file= --leasefile-ro \
    --user="$(id -un)" --group="$(id -gn)" --port=0 --bind-interfaces \
    --interface="$interface" --enable-tftp="$interface" --tftp-root="$root" \
    --dhcp-range="$network,proxy" --dhcp-mac="set:saeos,$mac" --dhcp-ignore='tag:!saeos' \
    "${pxe_args[@]}" --log-dhcp --log-facility=-
