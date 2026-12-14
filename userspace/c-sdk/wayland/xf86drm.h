#ifndef _SAEOS_XF86DRM_H
#define _SAEOS_XF86DRM_H

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/types.h>

#define DRM_NODE_PRIMARY 0
#define DRM_NODE_CONTROL 1
#define DRM_NODE_RENDER  2
#define DRM_NODE_MAX     3

#define DRM_CAP_DUMB_BUFFER          0x1
#define DRM_CAP_PRIME                0x5
#define DRM_CAP_SYNCOBJ              0x13
#define DRM_CAP_SYNCOBJ_TIMELINE     0x14
#define DRM_PRIME_CAP_IMPORT         0x1
#define DRM_PRIME_CAP_EXPORT         0x2
#define DRM_CLOEXEC                  02000000
#define DRM_RDWR                     02
#define DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL       (1U << 0)
#define DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT (1U << 1)
#define DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE (1U << 2)
#define DRM_SYNCOBJ_CREATE_SIGNALED           (1U << 0)
#define DRM_IOCTL_SYNCOBJ_EVENTFD             0xC02064CFUL

typedef unsigned int drm_magic_t;

struct drm_syncobj_eventfd {
    uint32_t handle;
    uint32_t flags;
    uint64_t point;
    int32_t fd;
    uint32_t pad;
};

typedef struct _drmDevice {
    char **nodes;
    int available_nodes;
    int bustype;
} drmDevice, *drmDevicePtr;

static inline int drmGetCap(int fd, uint64_t cap, uint64_t *val) {
    (void)fd; (void)cap; if (val) *val = 0; return -ENOSYS;
}
static inline int drmGetNodeTypeFromFd(int fd) { (void)fd; return -1; }
static inline char *drmGetDeviceNameFromFd2(int fd) { (void)fd; return NULL; }
static inline char *drmGetRenderDeviceNameFromFd(int fd) { (void)fd; return NULL; }
static inline int drmGetDevice2(int fd, uint32_t flags, drmDevicePtr *device) {
    (void)fd; (void)flags; if (device) *device = NULL; return -ENOSYS;
}
static inline int drmGetDevices2(uint32_t flags, drmDevicePtr devices[], int max_devices) {
    (void)flags; (void)devices; (void)max_devices; return 0;
}
static inline int drmGetDeviceFromDevId(dev_t dev_id, uint32_t flags, drmDevicePtr *device) {
    (void)dev_id; (void)flags; if (device) *device = NULL; return -ENOSYS;
}
static inline void drmFreeDevice(drmDevicePtr *device) { (void)device; }
static inline int drmIsMaster(int fd) { (void)fd; return 0; }
static inline int drmGetMagic(int fd, drm_magic_t *magic) { (void)fd; if (magic) *magic = 0; return -ENOSYS; }
static inline int drmAuthMagic(int fd, drm_magic_t magic) { (void)fd; (void)magic; return -ENOSYS; }
static inline int drmIoctl(int fd, unsigned long req, void *arg) { (void)fd; (void)req; (void)arg; errno = ENOSYS; return -1; }
static inline int drmPrimeHandleToFD(int fd, uint32_t handle, uint32_t flags, int *prime_fd) {
    (void)fd; (void)handle; (void)flags; (void)prime_fd; errno = ENOSYS; return -1;
}
static inline int drmPrimeFDToHandle(int fd, int prime_fd, uint32_t *handle) {
    (void)fd; (void)prime_fd; (void)handle; errno = ENOSYS; return -1;
}
static inline int drmCloseBufferHandle(int fd, uint32_t handle) {
    (void)fd; (void)handle; errno = ENOSYS; return -1;
}
static inline int drmModeCreateDumbBuffer(int fd, uint32_t w, uint32_t h, uint32_t bpp, uint32_t flags,
                                          uint32_t *handle, uint32_t *pitch, uint64_t *size) {
    (void)fd; (void)w; (void)h; (void)bpp; (void)flags; (void)handle; (void)pitch; (void)size;
    errno = ENOSYS; return -1;
}
static inline int drmModeDestroyDumbBuffer(int fd, uint32_t handle) { (void)fd; (void)handle; return -ENOSYS; }
static inline int drmModeMapDumbBuffer(int fd, uint32_t handle, uint64_t *offset) {
    (void)fd; (void)handle; (void)offset; errno = ENOSYS; return -1;
}
static inline int drmModeCreateLease(int fd, const uint32_t *objects, int num_objects, int flags, uint32_t *lessee_id) {
    (void)fd; (void)objects; (void)num_objects; (void)flags; (void)lessee_id; errno = ENOSYS; return -1;
}
static inline int drmSyncobjCreate(int fd, uint32_t flags, uint32_t *handle) {
    (void)fd; (void)flags; (void)handle; errno = ENOSYS; return -1;
}
static inline int drmSyncobjDestroy(int fd, uint32_t handle) { (void)fd; (void)handle; return -ENOSYS; }
static inline int drmSyncobjFDToHandle(int fd, int obj_fd, uint32_t *handle) {
    (void)fd; (void)obj_fd; (void)handle; errno = ENOSYS; return -1;
}
static inline int drmSyncobjExportSyncFile(int fd, uint32_t handle, int *sync_file_fd) {
    (void)fd; (void)handle; (void)sync_file_fd; errno = ENOSYS; return -1;
}
static inline int drmSyncobjImportSyncFile(int fd, uint32_t handle, int sync_file_fd) {
    (void)fd; (void)handle; (void)sync_file_fd; errno = ENOSYS; return -1;
}
static inline int drmSyncobjTransfer(int fd, uint32_t dst_handle, uint64_t dst_point,
                                     uint32_t src_handle, uint64_t src_point, uint32_t flags) {
    (void)fd; (void)dst_handle; (void)dst_point; (void)src_handle; (void)src_point; (void)flags;
    errno = ENOSYS; return -1;
}
static inline int drmSyncobjWait(int fd, uint32_t *handles, unsigned num_handles,
                                 int64_t timeout_nsec, unsigned flags, uint32_t *first_signaled) {
    (void)fd; (void)handles; (void)num_handles; (void)timeout_nsec; (void)flags; (void)first_signaled;
    errno = ENOSYS; return -1;
}
static inline int drmSyncobjTimelineWait(int fd, uint32_t *handles, uint64_t *points, unsigned num_handles,
                                         int64_t timeout_nsec, unsigned flags, uint32_t *first_signaled) {
    (void)fd; (void)handles; (void)points; (void)num_handles; (void)timeout_nsec; (void)flags; (void)first_signaled;
    errno = ENOSYS; return -1;
}

static inline char *drmGetFormatName(uint32_t format) {
    char *s = (char *)malloc(5);
    if (!s) return NULL;
    s[0] = (char)(format & 0xff);
    s[1] = (char)((format >> 8) & 0xff);
    s[2] = (char)((format >> 16) & 0xff);
    s[3] = (char)((format >> 24) & 0xff);
    s[4] = '\0';
    return s;
}
static inline char *drmGetFormatModifierVendor(uint64_t modifier) { (void)modifier; return NULL; }
static inline char *drmGetFormatModifierName(uint64_t modifier) { (void)modifier; return NULL; }

#endif
