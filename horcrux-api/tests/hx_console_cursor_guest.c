/* Draw through the virtio-gpu hardware cursor plane. No pixels are written
 * to the guest scanout, so the viewer can only show this via Cursor messages. */
#include <drm.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

static void checked_ioctl(int fd, unsigned long request, void *arg)
{
    if (ioctl(fd, request, arg) < 0) {
        perror("DRM cursor fixture");
        exit(1);
    }
}

int main(void)
{
    int fd = open("/dev/dri/card0", O_RDWR);
    if (fd < 0) {
        perror("open virtio-gpu");
        return 1;
    }
    uint32_t crtc;
    struct drm_mode_card_res resources = {
        .crtc_id_ptr = (uintptr_t)&crtc, .count_crtcs = 1,
    };
    checked_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &resources);
    if (resources.count_crtcs != 1) {
        fprintf(stderr, "expected one virtio-gpu CRTC\n");
        return 1;
    }

    struct drm_mode_create_dumb buffer = { .width = 64, .height = 64, .bpp = 32 };
    checked_ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &buffer);
    struct drm_mode_map_dumb map = { .handle = buffer.handle };
    checked_ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &map);
    void *pixels = mmap(NULL, buffer.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, map.offset);
    if (pixels == MAP_FAILED) {
        perror("map cursor pixels");
        return 1;
    }

    /* A magenta square offset from the hotspot, with transparent padding. */
    for (unsigned y = 12; y < 28; y++) {
        uint32_t *row = (uint32_t *)((char *)pixels + y * buffer.pitch);
        for (unsigned x = 12; x < 28; x++)
            row[x] = 0xffff00ff;
    }
    struct drm_mode_cursor2 cursor = {
        .crtc_id = crtc, .flags = DRM_MODE_CURSOR_BO | DRM_MODE_CURSOR_MOVE,
        .handle = buffer.handle, .width = 64, .height = 64, .hot_x = 8, .hot_y = 8,
        .x = 128, .y = 128,
    };
    checked_ioctl(fd, DRM_IOCTL_MODE_CURSOR2, &cursor);
    sleep(24); /* hold long enough that a loaded runner's slow screenshot polling still sees each state */
    cursor.flags = DRM_MODE_CURSOR_MOVE;
    cursor.x = 384;
    cursor.y = 256;
    checked_ioctl(fd, DRM_IOCTL_MODE_CURSOR2, &cursor);
    sleep(24); /* hold long enough that a loaded runner's slow screenshot polling still sees each state */
    cursor.flags = DRM_MODE_CURSOR_BO;
    cursor.handle = 0;
    checked_ioctl(fd, DRM_IOCTL_MODE_CURSOR2, &cursor);
    close(fd);
}
