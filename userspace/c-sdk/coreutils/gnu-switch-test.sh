# Automated QEMU smoke test for GNU_CORE_UTILS=y (initramfs-gnu.cpio).
# Uses only SaeOS /bin/sh (simple commands, redirections, and $?).
/bin/ls --version > /tmp/ls-ver.txt
/bin/head -n 1 /tmp/ls-ver.txt
/bin/ldd /bin/ls
/bin/ldd /bin/tty
/bin/ldd /bin/stty
/bin/tty < /dev/console
/bin/tty -s < /dev/console
/bin/echo tty-silent-status-$?
/bin/tty < /dev/null
/bin/echo notty-status-$?
/bin/stty -a < /dev/console > /tmp/stty-a.txt
/bin/echo stty-a-status-$?
/bin/stty size < /dev/console
/bin/stty -echo < /dev/console
/bin/echo stty-noecho-status-$?
/bin/stty sane < /dev/console
/bin/echo stty-sane-status-$?
/bin/stdbuf -oL /bin/echo stdbuf-auto-ok
/bin/mkdir -p /tmp/gnu-work/sub
/bin/printf 'banana\napple\napple\n' > /tmp/gnu-work/fruit.txt
/bin/sort /tmp/gnu-work/fruit.txt > /tmp/gnu-work/sorted.txt
/bin/uniq /tmp/gnu-work/sorted.txt > /tmp/gnu-work/uniq.txt
/bin/wc -l /tmp/gnu-work/uniq.txt
/bin/sha256sum /tmp/gnu-work/fruit.txt > /tmp/gnu-work/fruit.sha256
/bin/sha256sum -c /tmp/gnu-work/fruit.sha256
/bin/echo sha256-status-$?
/bin/rm -rf /tmp/gnu-work
/bin/test -x /bin/sysctl
/bin/echo sysctl-status-$?
/bin/test -x /bin/mount
/bin/echo mount-status-$?
/bin/test -x /bin/lspci
/bin/echo lspci-status-$?
/bin/ldd /bin/doas
/bin/stat -c '%a' /bin/doas
/bin/doas -C /etc/doas.conf
/bin/echo doas-conf-status-$?

# Phase 1 GNU utilities smoke tests (diffutils, patch, gzip, gawk, which,
# time, bc/dc, ed, m4, findutils, tar, cpio).
/bin/mkdir -p /tmp/p1/tree /tmp/p1/untar /tmp/p1/uncpio
/bin/printf 'line1\nold\nline3\n' > /tmp/p1/a.txt
/bin/printf 'line1\nnew\nline3\n' > /tmp/p1/b.txt
/bin/diff -u /tmp/p1/a.txt /tmp/p1/b.txt > /tmp/p1/a.patch
/bin/patch /tmp/p1/a.txt < /tmp/p1/a.patch > /dev/null
/bin/cmp -s /tmp/p1/a.txt /tmp/p1/b.txt
/bin/echo patch-cmp-status-$?

/bin/printf 'gzip-roundtrip-ok\n' > /tmp/p1/gz.txt
/bin/gzip /tmp/p1/gz.txt
/bin/zcat /tmp/p1/gz.txt.gz
/bin/gunzip /tmp/p1/gz.txt.gz

/bin/printf '10\n20\n30\n' > /tmp/p1/nums.txt
/bin/gawk '{s+=$1} END {printf "gawk-sum-%d\n", s}' /tmp/p1/nums.txt
/bin/which ls
/bin/time -f 'time-elapsed-%e' /bin/true 2> /tmp/p1/time.out
/bin/echo time-status-$?

/bin/printf '20 + 22\n' > /tmp/p1/bc.in
/bin/bc < /tmp/p1/bc.in > /tmp/p1/bc.out
/bin/printf 'bc-out-'
/bin/cat /tmp/p1/bc.out
/bin/printf '3 4 + p\n' > /tmp/p1/dc.in
/bin/dc < /tmp/p1/dc.in > /tmp/p1/dc.out
/bin/printf 'dc-out-'
/bin/cat /tmp/p1/dc.out

/bin/printf 'hello-world\n' > /tmp/p1/ed.txt
/bin/printf '1s/world/saeos/\nw\nq\n' > /tmp/p1/ed.in
/bin/ed -s /tmp/p1/ed.txt < /tmp/p1/ed.in
/bin/printf 'ed-out-'
/bin/cat /tmp/p1/ed.txt

/bin/printf 'define(GREET, SAEOS-OK)m4-out-GREET\n' > /tmp/p1/m4.in
/bin/m4 /tmp/p1/m4.in

/bin/printf 'one\n' > /tmp/p1/tree/f1.txt
/bin/printf 'two\n' > /tmp/p1/tree/f2.txt
/bin/find /tmp/p1/tree -name '*.txt' > /tmp/p1/found.txt
/bin/xargs /bin/cat < /tmp/p1/found.txt > /tmp/p1/all.txt
/bin/wc -l /tmp/p1/all.txt > /tmp/p1/wc.out
/bin/gawk '{printf "find-xargs-count-%s\n", $1}' /tmp/p1/wc.out

/bin/printf 'tar-gz-roundtrip-ok\n' > /tmp/p1/tree/hello.txt
/bin/tar -czf /tmp/p1/arc.tar.gz -C /tmp/p1/tree hello.txt
/bin/tar -xzf /tmp/p1/arc.tar.gz -C /tmp/p1/untar
/bin/cat /tmp/p1/untar/hello.txt

/bin/printf 'cpio-roundtrip-ok\n' > /tmp/p1/cpio.txt
/bin/printf '/tmp/p1/cpio.txt\n' > /tmp/p1/cpio.list
/bin/cpio -o --quiet < /tmp/p1/cpio.list > /tmp/p1/arc.cpio
/bin/rm -f /tmp/p1/cpio.txt
/bin/cpio -i --quiet < /tmp/p1/arc.cpio
/bin/cat /tmp/p1/cpio.txt

/bin/rm -rf /tmp/p1
/bin/echo "GNU_CORE_UTILS=y image test: PASS"
