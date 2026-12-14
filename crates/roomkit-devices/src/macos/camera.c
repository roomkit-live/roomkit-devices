// Core Media I/O's output queue feeds the sink of our camera extension.
// Never start an input stream or fall back to the default device.
#include <CoreMediaIO/CMIOHardware.h>
#include <CoreMedia/CoreMedia.h>
#include <CoreVideo/CoreVideo.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    CMIODeviceID device;
    CMIOStreamID stream;
    CMSimpleQueueRef queue;
    CMVideoFormatDescriptionRef format;
    CVPixelBufferPoolRef pool;
    CFDictionaryRef limit;
    bool started;
} Camera;

static OSStatus get(CMIOObjectID id, UInt32 selector, void *value, UInt32 size) {
    CMIOObjectPropertyAddress key = {selector, kCMIOObjectPropertyScopeGlobal,
                                     kCMIOObjectPropertyElementMain};
    UInt32 used = 0;
    OSStatus err = CMIOObjectGetPropertyData(id, &key, 0, NULL, size, &used, value);
    return err ? err : (used == size ? 0 : -1);
}

static CMIOObjectID *objects(CMIOObjectID id, UInt32 selector, size_t *count) {
    CMIOObjectPropertyAddress key = {selector, kCMIOObjectPropertyScopeGlobal,
                                     kCMIOObjectPropertyElementMain};
    UInt32 size = 0;
    *count = 0;
    if (CMIOObjectGetPropertyDataSize(id, &key, 0, NULL, &size) || !size) return NULL;
    CMIOObjectID *items = malloc(size);
    if (!items || get(id, selector, items, size)) {
        free(items);
        return NULL;
    }
    *count = size / sizeof(*items);
    return items;
}

static CMIODeviceID find_camera(void) {
    size_t n;
    CMIOObjectID *items = objects(kCMIOObjectSystemObject, kCMIOHardwarePropertyDevices, &n);
    CMIODeviceID device = 0;
    for (size_t i = 0; i < n; ++i) {
        CFStringRef uid = NULL;
        if (!get(items[i], kCMIODevicePropertyDeviceUID, &uid, sizeof(uid)) && uid) {
            if (CFEqual(uid, CFSTR("B0BF6D04-E3B9-4471-A2EA-A0D28BCEFA19"))) device = items[i];
            CFRelease(uid);
            if (device) break;
        }
    }
    free(items);
    return device;
}

void rk_camera_close(Camera *c) {
    if (c->started) CMIODeviceStopStream(c->device, c->stream);
    if (c->queue) CFRelease(c->queue);
    if (c->format) CFRelease(c->format);
    if (c->pool) CFRelease(c->pool);
    if (c->limit) CFRelease(c->limit);
    free(c);
}

static void set_number(CFMutableDictionaryRef dict, CFStringRef key, int value) {
    CFNumberRef number = CFNumberCreate(NULL, kCFNumberIntType, &value);
    CFDictionarySetValue(dict, key, number);
    CFRelease(number);
}

// A null callback unregisters the queue. We poll its bounded capacity instead
// of retaining a pointer to the writer on the Core Media I/O callback thread.
static void queue_changed(CMIOStreamID stream, void *token, void *context) {
    (void)stream;
    (void)token;
    (void)context;
}

int rk_camera_open(const char *name, Camera **out) {
    if (*name && strcmp(name, "RoomKit Camera")) return -1;
    Camera *c = calloc(1, sizeof(*c));
    if (!c) return memFullErr;
    c->device = find_camera();
    OSStatus status = -1;
    if (!c->device) goto error;
    size_t n;
    CMIOObjectID *items = objects(c->device, kCMIODevicePropertyStreams, &n);
    for (size_t i = 0; i < n; ++i) {
        UInt32 direction = 1;
        if (!get(items[i], kCMIOStreamPropertyDirection, &direction, sizeof(direction)) && !direction)
            c->stream = items[i];
    }
    free(items);
    if (!c->stream) {
        status = -2;
        goto error;
    }
    CFMutableDictionaryRef attrs = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                                             &kCFTypeDictionaryValueCallBacks);
    set_number(attrs, kCVPixelBufferWidthKey, 1280);
    set_number(attrs, kCVPixelBufferHeightKey, 720);
    set_number(attrs, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA);
    CFDictionaryRef surface = CFDictionaryCreate(NULL, NULL, NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                                 &kCFTypeDictionaryValueCallBacks);
    CFDictionarySetValue(attrs, kCVPixelBufferIOSurfacePropertiesKey, surface);
    CFRelease(surface);
    status = CVPixelBufferPoolCreate(NULL, NULL, attrs, &c->pool);
    CFRelease(attrs);
    if (status) goto error;
    CFMutableDictionaryRef limit = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                                             &kCFTypeDictionaryValueCallBacks);
    set_number(limit, kCVPixelBufferPoolAllocationThresholdKey, 8);
    c->limit = limit;
    status =
        CMVideoFormatDescriptionCreate(NULL, kCVPixelFormatType_32BGRA, 1280, 720, NULL, &c->format);
    if (status) goto error;
    status = CMIOStreamCopyBufferQueue(c->stream, queue_changed, NULL, &c->queue);
    if (status || !c->queue) goto error;
    status = CMIODeviceStartStream(c->device, c->stream);
    if (status) goto error;
    c->started = true;
    *out = c;
    return 0;
error:
    rk_camera_close(c);
    return status ? status : -2;
}

int rk_camera_write(Camera *c, const uint8_t *pixels) {
    if (CMSimpleQueueGetCount(c->queue) >= CMSimpleQueueGetCapacity(c->queue)) return 1;
    CVPixelBufferRef image = NULL;
    OSStatus status =
        CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(NULL, c->pool, c->limit, &image);
    if (status == kCVReturnWouldExceedAllocationThreshold) return 1;
    if (status) return status;
    status = CVPixelBufferLockBaseAddress(image, 0);
    if (!status) {
        size_t stride = CVPixelBufferGetBytesPerRow(image);
        uint8_t *dst = CVPixelBufferGetBaseAddress(image);
        for (size_t y = 0; y < 720; ++y)
            memcpy(dst + y * stride, pixels + y * 5120, 5120);
        CVPixelBufferUnlockBaseAddress(image, 0);
        CMSampleTimingInfo timing = {CMTimeMake(1, 30), CMClockGetTime(CMClockGetHostTimeClock()),
                                     kCMTimeInvalid};
        CMSampleBufferRef sample = NULL;
        status = CMSampleBufferCreateReadyWithImageBuffer(NULL, image, c->format, &timing, &sample);
        if (!status) {
            // CMIO consumes the +1 reference on successful enqueue.
            status = CMSimpleQueueEnqueue(c->queue, sample);
            if (status) CFRelease(sample);
        }
    }
    CVPixelBufferRelease(image);
    return status;
}
