#!/bin/sh
export XDG_RUNTIME_DIR=/run/user/0
export SAEOS_GPU_DEV=/dev/gpu/0/modeset
/usr/bin/tinywl -s "/usr/bin/saeos-wl-demo --color ff3366 --solid --ready-marker --exit-after-commit"
exit 0
