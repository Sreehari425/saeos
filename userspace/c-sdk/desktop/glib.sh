# Pango only needs GListModel from GIO. Build that upstream implementation
# with GObject's generic marshaller and omit the networking and desktop stack.
sed -e '/^#if !defined (__GIO_GIO_H_INSIDE__)/,/^#endif/d' \
    -e 's|#include <gio/giotypes.h>|#include <glib-object.h>|' \
    -e 's/^GIO_AVAILABLE_IN_.*/GOBJECT_AVAILABLE_IN_ALL/' src/glib/gio/glistmodel.h >src/glib/gobject/glistmodel.h
sed -e '/#include "gmarshal-internal.h"/d' \
    -e '/g_signal_set_va_marshaller/,/);/d' \
    -e 's/_g_cclosure_marshal_VOID__UINT_UINT_UINT/NULL/' \
    src/glib/gio/glistmodel.c >src/glib/gobject/glistmodel.c
meson_port glib -Dtests=false -Dxattr=false -Dc_args="-include$port/long-double.h -D_GNU_SOURCE"
install -m644 src/glib/gobject/glistmodel.h sysroot/usr/include/glib-2.0/
