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
/bin/echo "GNU_CORE_UTILS=y image test: PASS"
