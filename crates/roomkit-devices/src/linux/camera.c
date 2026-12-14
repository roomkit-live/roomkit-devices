// V4L2 output to a loopback device only. Check sysfs before opening any node.
#include <errno.h>
#include <fcntl.h>
#include <glob.h>
#include <linux/videodev2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include "../camera_nv12.h"

typedef struct {
    int fd;
    uint8_t image[RK_BYTES];
} Camera;

static int open_node(const char *path, int named) {
    char sys[128], label[64];
    if (strncmp(path, "/dev/video", 10) || !path[10] || path[10 + strspn(path + 10, "0123456789")])
        return -1;
    if (snprintf(sys, sizeof sys, "/sys/devices/virtual/video4linux/%s/name", path + 5) >=
        (int)sizeof sys)
        return -1;
    FILE *file = fopen(sys, "r");
    if (!file) return -1;
    int matches = fgets(label, sizeof label, file) && (!named || !strcmp(label, "RoomKit Camera\n"));
    fclose(file);
    if (!matches) return -1;
    int fd = open(path, O_WRONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) return -errno;
    struct v4l2_capability cap = {0};
    if (ioctl(fd, VIDIOC_QUERYCAP, &cap) < 0 || (strncmp((char *)cap.driver, "v4l2 loopback", 13) &&
                                                 strncmp((char *)cap.driver, "v4l2loopback", 12))) {
        close(fd);
        return -1;
    }
    if (flock(fd, LOCK_EX | LOCK_NB) < 0 || !(cap.device_caps & V4L2_CAP_VIDEO_OUTPUT)) {
        close(fd);
        return -EBUSY;
    }
    return fd;
}

int rk_camera_open(const char *path, Camera **out) {
    int fd = -1;
    if (!*path || !strcmp(path, "RoomKit Camera")) {
        glob_t nodes = {0};
        if (!glob("/dev/video[0-9]*", 0, NULL, &nodes)) {
            for (size_t i = 0; i < nodes.gl_pathc; ++i) {
                fd = open_node(nodes.gl_pathv[i], 1);
                if (fd != -1) break;
            }
        }
        globfree(&nodes);
    } else {
        fd = open_node(path, 0);
    }
    if (fd < 0) return fd == -ENOENT ? -1 : fd;

    struct v4l2_format fmt = {.type = V4L2_BUF_TYPE_VIDEO_OUTPUT};
    fmt.fmt.pix.width = RK_WIDTH;
    fmt.fmt.pix.height = RK_HEIGHT;
    fmt.fmt.pix.pixelformat = V4L2_PIX_FMT_NV12;
    fmt.fmt.pix.field = V4L2_FIELD_NONE;
    fmt.fmt.pix.colorspace = V4L2_COLORSPACE_SMPTE170M;
    if (ioctl(fd, VIDIOC_S_FMT, &fmt) < 0) goto error;
    if (fmt.fmt.pix.width != RK_WIDTH || fmt.fmt.pix.height != RK_HEIGHT ||
        fmt.fmt.pix.pixelformat != V4L2_PIX_FMT_NV12 || fmt.fmt.pix.bytesperline != RK_WIDTH ||
        fmt.fmt.pix.sizeimage != RK_BYTES) {
        errno = EINVAL;
        goto error;
    }
    struct v4l2_streamparm rate = {.type = V4L2_BUF_TYPE_VIDEO_OUTPUT};
    rate.parm.output.timeperframe = (struct v4l2_fract){1, 30};
    if (ioctl(fd, VIDIOC_S_PARM, &rate) < 0) goto error;
    Camera *c = malloc(sizeof *c);
    if (!c) goto error;
    c->fd = fd;
    *out = c;
    return 0;
error:
    {
        int status = -errno;
        close(fd);
        return status;
    }
}

int rk_camera_write(Camera *c, const uint8_t *pixels) {
    rk_nv12(pixels, c->image);
    ssize_t n;
    do {
        n = write(c->fd, c->image, RK_BYTES);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return errno == EAGAIN ? 1 : -errno;
    return n == RK_BYTES ? 0 : -EIO;
}

void rk_camera_close(Camera *c) {
    close(c->fd);
    free(c);
}
