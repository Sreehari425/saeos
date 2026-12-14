#!/bin/bash
# Functional + dynamic-linking smoke suite for guest-built GNU Coreutils.
set -eu

export PATH=/usr/libexec/saeos-bash:/bin:/usr/bin
bin_dir="$1"
work="$2/coreutils-smoke"
mkdir -p "$work"

# 1. Verify dynamic linking against /lib/libc.so.1 via DynaSae.
for prog in ls cat cp mv rm sort uniq wc sha256sum stat date id tty stty; do
    test -x "$bin_dir/$prog"
    ldd "$bin_dir/$prog" | grep -q '/lib/libc.so.1'
done

# 2. Verify DynaSae loader statistics trace runs cleanly.
LD_DEBUG=statistics "$bin_dir/true" 2>"$work/stats.log"
grep -q 'statistics: final ' "$work/stats.log"

# 3. Exercise representative coreutils end-to-end.
printf 'banana\napple\napple\ncherry\n' > "$work/fruit.txt"
test "$("$bin_dir/sort" "$work/fruit.txt" | "$bin_dir/uniq" | "$bin_dir/wc" -l)" -eq 3
test "$("$bin_dir/head" -n 2 "$work/fruit.txt" | "$bin_dir/tail" -n 1)" = "apple"
test "$("$bin_dir/tr" 'a-z' 'A-Z' < "$work/fruit.txt" | "$bin_dir/head" -n 1)" = "BANANA"
test "$("$bin_dir/seq" 1 5 | "$bin_dir/paste" -sd+ -)" = "1+2+3+4+5"
test "$("$bin_dir/expr" 40 + 2)" = "42"
test "$("$bin_dir/basename" /usr/share/saeos-dev/bootstrap-coreutils.sh .sh)" = "bootstrap-coreutils"
test "$("$bin_dir/dirname" /usr/share/saeos-dev/bootstrap-coreutils.sh)" = "/usr/share/saeos-dev"

printf 'hello saeos\n' | "$bin_dir/base64" > "$work/b64.txt"
test "$("$bin_dir/base64" -d < "$work/b64.txt")" = "hello saeos"

"$bin_dir/mkdir" -p "$work/tree/sub"
"$bin_dir/cp" "$work/fruit.txt" "$work/tree/sub/copy.txt"
"$bin_dir/cp" -r "$work/tree" "$work/tree2"
"$bin_dir/ln" -s sub/copy.txt "$work/tree2/link.txt"
test "$("$bin_dir/readlink" "$work/tree2/link.txt")" = "sub/copy.txt"
"$bin_dir/chmod" 644 "$work/tree2/sub/copy.txt"
"$bin_dir/touch" "$work/tree2/touched"
"$bin_dir/stat" -c '%s' "$work/tree2/sub/copy.txt" > /dev/null
"$bin_dir/ls" -la "$work/tree2" > /dev/null
"$bin_dir/du" -sk "$work/tree2" > /dev/null
"$bin_dir/sha256sum" "$work/fruit.txt" > "$work/fruit.sha256"
"$bin_dir/sha256sum" -c "$work/fruit.sha256" > /dev/null
"$bin_dir/rm" -rf "$work/tree" "$work/tree2"
test ! -e "$work/tree2"

test "$("$bin_dir/uname" -s)" = "SaeOS"
"$bin_dir/id" > /dev/null
"$bin_dir/env" SAEOS_COREUTILS_OK=1 "$bin_dir/printenv" SAEOS_COREUTILS_OK | grep -qx '1'

# 4. Verify tty and stty against /dev/console and non-tty stdin.
case "$("$bin_dir/tty" < /dev/console)" in
    /dev/tty*) ;;
    *)
        echo "unexpected tty output for /dev/console" >&2
        exit 1
        ;;
esac
"$bin_dir/tty" -s < /dev/console
if "$bin_dir/tty" < /dev/null > "$work/notty.out"; then
    echo "tty < /dev/null unexpectedly succeeded" >&2
    exit 1
fi
grep -qx 'not a tty' "$work/notty.out"
"$bin_dir/stty" -a < /dev/console > "$work/stty-before.txt"
"$bin_dir/stty" size < /dev/console | grep -qE '^[0-9]+ [0-9]+$'
"$bin_dir/stty" -echo < /dev/console
"$bin_dir/stty" -a < /dev/console | grep -q -- '-echo'
"$bin_dir/stty" sane < /dev/console
"$bin_dir/stty" -a < /dev/console | grep -q ' echo '

# 5. Verify stdbuf + libstdbuf.so (uses LD_PRELOAD on DynaSae!).
if test -x "$bin_dir/stdbuf" && test -f "$bin_dir/libstdbuf.so"; then
    ldd "$bin_dir/stdbuf" | grep -q '/lib/libc.so.1'
    ldd "$bin_dir/libstdbuf.so" | grep -q '/lib/libc.so.1'
    test "$(LD_PRELOAD="$bin_dir/libstdbuf.so" _STDBUF_O=L "$bin_dir/echo" stdbuf-ok)" = "stdbuf-ok"
fi

printf 'GNU Coreutils dynamic smoke suite: PASS\n'
