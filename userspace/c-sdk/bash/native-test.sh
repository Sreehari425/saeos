set -eu
export PATH=/bin:/usr/bin LC_ALL=C
mkdir /tmp/bash-test
cd /tmp/bash-test

/bin/bash --noprofile --norc /test/bash-smoke.sh "$PWD"
printf '%s\n' 'SaeOS cross-built Bash: PASS'

/bin/bash --noprofile --norc /usr/share/saeos-dev/bash/native-build.sh
"$PWD/bash-native/build/bash" --noprofile --norc /test/bash-smoke.sh "$PWD"
printf '%s\n' 'SaeOS guest-built Bash: PASS'
