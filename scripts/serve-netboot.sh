#!/usr/bin/env bash
# Serve the published BIOS boot files to a single PXE client on the bench LAN.
set -euo pipefail

if [[ $# -ne 5 || -z "$1" || -z "$2" || -z "$3" || -z "$4" ]]; then
    echo 'usage: make netboot-serve NETBOOT_IFACE=<interface> NETBOOT_NETWORK=<IPv4 network> NETBOOT_MAC=<client MAC> [NETBOOT_HTTP_PORT=8090]' >&2
    exit 2
fi
root=$(realpath -m -- "$1")
interface=$2
network=$3
mac=$4
http_port=$5

if [[ ! -r "$root/boot/grub/grub.cfg" || ! -r "$root/boot/grub/i386-pc/core.0" ]]; then
    echo "netboot-serve: no published build in $root (run make netboot first)" >&2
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
bootfile=$("$(dirname "$0")/make-netboot-loader.sh" "$root" "$server_ip" "$http_port")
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
        echo "netboot-serve: could not start the initramfs HTTP server" >&2
        exit 1
    fi
    printf "%s\n" "$ready"

    "$@" &
    servers+=("$!")
    wait -n "${servers[@]}"
' netboot-serve "$(id -u)" "$(id -g)" "$drop_privileges" "$python" "$server_ip" "$http_port" "$root" \
    "$dnsmasq" --keep-in-foreground --conf-file=/dev/null --pid-file= \
    --user="$(id -un)" --group="$(id -gn)" --port=0 --bind-interfaces \
    --interface="$interface" --enable-tftp="$interface" --tftp-root="$root" \
    --dhcp-range="$network,proxy" --dhcp-mac="set:saeos,$mac" --dhcp-ignore='tag:!saeos' \
    --pxe-service="tag:saeos,x86PC,SaeOS,$bootfile" --log-dhcp --log-facility=-
