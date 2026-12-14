// Packed BGRA to limited-range BT.601 NV12. Camera inputs and outputs are
// tightly packed 1280x720 images. Average chroma across each 2x2 block.
#pragma once
#include <stdint.h>

enum { RK_WIDTH = 1280, RK_HEIGHT = 720, RK_BYTES = RK_WIDTH * RK_HEIGHT * 3 / 2 };

static void rk_nv12(const uint8_t *src, uint8_t *dst) {
    uint8_t *uv = dst + RK_WIDTH * RK_HEIGHT;
    for (int y = 0; y < RK_HEIGHT; y += 2) {
        for (int x = 0; x < RK_WIDTH; x += 2) {
            int b = 0, g = 0, r = 0;
            for (int j = 0; j < 2; ++j) {
                int i = (y + j) * RK_WIDTH + x;
                for (int k = i; k < i + 2; ++k) {
                    const uint8_t *p = src + 4 * k;
                    dst[k] = (uint8_t)(16 + ((66 * p[2] + 129 * p[1] + 25 * p[0] + 128) >> 8));
                    b += p[0];
                    g += p[1];
                    r += p[2];
                }
            }
            *uv++ = (uint8_t)((131584 - 38 * r - 74 * g + 112 * b) >> 10);
            *uv++ = (uint8_t)((131584 + 112 * r - 94 * g - 18 * b) >> 10);
        }
    }
}
