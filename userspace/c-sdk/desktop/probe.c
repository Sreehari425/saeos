/* Installed only in the no-supplementary-groups test image. */
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <saeos/display.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    assert(getuid() && getuid() == geteuid() && getgid() == getuid());
    assert(open("/dev/gpu/0/modeset", O_RDWR) < 0 && errno == EACCES);
    if (argc == 2 && !strcmp(argv[1], "seat")) {
        assert(open("/dev/fb0", O_RDWR) < 0 && errno == EACCES);
        pid_t pid = fork();
        assert(pid >= 0);
        if (!pid) {
            assert(setpgid(0, 0) == 0);
            assert(ioctl(0, SAEOS_VT_ACQUIRE, NULL) < 0 && errno == EACCES);
            _exit(0);
        }
        int status;
        assert(waitpid(pid, &status, 0) == pid && status == 0);
    } else if (argc == 2 && !strcmp(argv[1], "size")) {
        struct winsize ws;
        assert(getpgrp() == tcgetpgrp(0));
        assert(!strcmp(getenv("TERM"), "foot"));
        assert(!strcmp(getenv("WLR_RENDERER"), "pixman"));
        assert(ioctl(0, TIOCGWINSZ, &ws) == 0);
        assert(ws.ws_col && ws.ws_row);
        printf("size %u %u\n", ws.ws_col, ws.ws_row);
        for (int fd = 3; fd < 256; ++fd) {
            struct saeos_gpu_info info;
            assert(ioctl(fd, SAEOS_GPU_INFO, &info) < 0);
            assert(ioctl(fd, SAEOS_VT_OPEN_GPU, NULL) < 0);
        }
    } else if (argc == 3 && !strcmp(argv[1], "deny")) {
        struct sockaddr_un address = {.sun_family = AF_UNIX};
        assert(strlen(argv[2]) < sizeof(address.sun_path));
        strcpy(address.sun_path, argv[2]);
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        assert(fd >= 0);
        assert(connect(fd, (struct sockaddr *)&address, sizeof(address)) < 0 && errno == EACCES);
        close(fd);
    } else if (argc == 3 && !strcmp(argv[1], "crash")) {
        int pid = atoi(argv[2]);
        assert(pid > 1 && kill(pid, SIGKILL) == 0);
    } else {
        return 2;
    }
    puts("probe PASS");
    return 0;
}
