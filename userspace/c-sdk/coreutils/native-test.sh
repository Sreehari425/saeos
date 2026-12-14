set -eu
export PATH=/bin:/usr/bin LC_ALL=C
mkdir -p /tmp/coreutils-test
cd /tmp/coreutils-test

# Verify OpenDoas is packaged in initramfs-dev.
[[ -x /bin/doas ]]
/bin/doas -C /etc/doas.conf

# Build GNU Coreutils natively and perform stage-2 replacement of /bin.
/bin/bash --noprofile --norc /usr/share/saeos-dev/bootstrap-coreutils.sh --install-system --dir /tmp/coreutils-test/coreutils-native

# Verify live /bin now runs self-hosted dynamic GNU Coreutils 9.7.
/bin/ls --version | /bin/head -n 1 | /usr/libexec/saeos-bash/grep -q 'GNU coreutils'
/bin/ldd /bin/ls | /usr/libexec/saeos-bash/grep -q '/lib/libc.so.1'
/bin/test "$(/bin/stdbuf -oL /bin/echo stage2-stdbuf-ok)" = "stage2-stdbuf-ok"
/bin/test "$(/bin/stat -c '%a' /bin/doas)" = "4755"
/bin/test -x /bin/su
/bin/test -x /bin/mount
/bin/test -x /bin/sysctl

# Run the full smoke suite against the live replaced /bin.
/bin/bash --noprofile --norc /test/coreutils-smoke.sh /bin /tmp/coreutils-test
printf '%s\n' 'SaeOS guest-built dynamic Coreutils: PASS'
