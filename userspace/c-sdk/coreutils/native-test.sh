set -eu
export PATH=/bin:/usr/bin LC_ALL=C
mkdir -p /tmp/coreutils-test
cd /tmp/coreutils-test

/bin/bash --noprofile --norc /usr/share/saeos-dev/bootstrap-coreutils.sh --dir /tmp/coreutils-test/coreutils-native
/bin/bash --noprofile --norc /test/coreutils-smoke.sh /tmp/coreutils-test/coreutils-native/build/src /tmp/coreutils-test
printf '%s\n' 'SaeOS guest-built dynamic Coreutils: PASS'
