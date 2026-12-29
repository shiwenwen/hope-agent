// Called on the AX worker only. Keep system objects, their lifetimes and
// availability checks on this side of the bridge. No picker or display filter.
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

API_AVAILABLE(macos(14.0))
static SCWindow *matchingWindow(pid_t pid, NSString *title, CGWindowID number,
                                CGRect bounds, dispatch_time_t deadline) {
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block SCShareableContent *content;
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                              onScreenWindowsOnly:YES
                                                completionHandler:^(SCShareableContent *result, NSError *error) {
        if (!error) content = result;
        dispatch_semaphore_signal(ready);
    }];
    if (dispatch_semaphore_wait(ready, deadline)) return nil;

    SCWindow *match = nil;
    for (SCWindow *window in content.windows) {
        if (window.owningApplication.processID != pid || ![window.title isEqualToString:title]) continue;
        if (match) return nil;
        match = window;
    }
    if (!match.isOnScreen || !match.windowID) return nil;
    if (number) return match.windowID == number ? match : nil;
    // Many AppKit windows do not expose AXWindowNumber. Never guess by
    // partial titles or relative position, even within the same process.
    CGRect frame = match.frame;
    if (CGRectIsEmpty(bounds) ||
        fabs(frame.origin.x - bounds.origin.x) > 1 || fabs(frame.origin.y - bounds.origin.y) > 1 ||
        fabs(frame.size.width - bounds.size.width) > 1 || fabs(frame.size.height - bounds.size.height) > 1)
        return nil;
    return match;
}

// Convert any backing pixel layout (including HDR) to bounded sRGB RGBA.
static NSData *copyPixels(CGImageRef image, uint32_t width, uint32_t height) {
    if (!image || !CGImageGetWidth(image) || !CGImageGetHeight(image)) return nil;
    NSMutableData *bytes = [NSMutableData dataWithLength:(NSUInteger)width * height * 4];
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!space) return nil;
    CGContextRef ctx = CGBitmapContextCreate(bytes.mutableBytes, width, height, 8, width * 4,
                                            space, kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(space);
    if (!ctx) return nil;
    CGContextDrawImage(ctx, CGRectMake(0, 0, width, height), image);
    CGContextRelease(ctx);
    return bytes;
}

// +1 CFData for Rust's CfOwned. A late completion never touches the caller's
// out parameters or borrowed title. All waits share a single time budget.
CFDataRef HACopyWindowPixels(pid_t pid, CFStringRef title, CGWindowID number,
                             double x, double y, double w, double h,
                             uint32_t *outWidth, uint32_t *outHeight, CGWindowID *outID) {
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            if ([NSThread isMainThread] || !CGPreflightScreenCaptureAccess()) return NULL;
            // Initialize CoreGraphics before SCContentFilter asks it for
            // display geometry, including in a fresh desktop process.
            if (CGMainDisplayID() == kCGNullDirectDisplay) return NULL;
            dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 1400 * NSEC_PER_MSEC);
            CGRect bounds = CGRectMake(x, y, w, h);
            NSString *name = (__bridge NSString *)title;
            SCWindow *target = matchingWindow(pid, name, number, bounds, deadline);
            if (!target || CGRectIsEmpty(target.frame)) return NULL;
            CGSize size = target.frame.size;
            if (!isfinite(size.width) || !isfinite(size.height)) return NULL;
            double scale = MIN(2.0, MIN(1280.0 / size.width, 960.0 / size.height));
            uint32_t width = MAX(1, lround(size.width * scale));
            uint32_t height = MAX(1, lround(size.height * scale));

            SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
            SCStreamConfiguration *config = [SCStreamConfiguration new];
            config.width = width;
            config.height = height;
            config.showsCursor = NO;
            config.ignoreShadowsSingleWindow = YES;
            config.ignoreGlobalClipSingleWindow = YES;
            if (@available(macOS 14.2, *)) config.includeChildWindows = NO;

            dispatch_semaphore_t ready = dispatch_semaphore_create(0);
            __block NSData *pixels;
            [SCScreenshotManager captureImageWithFilter:filter configuration:config
                                       completionHandler:^(CGImageRef image, NSError *error) {
                if (!error) pixels = copyPixels(image, width, height);
                dispatch_semaphore_signal(ready);
            }];
            if (dispatch_semaphore_wait(ready, deadline) || !pixels) return NULL;
            SCWindow *current = matchingWindow(pid, name, number, bounds, deadline);
            if (current.windowID != target.windowID || !CGRectEqualToRect(target.frame, current.frame)) return NULL;
            *outID = target.windowID;
            *outWidth = width;
            *outHeight = height;
            return (__bridge_retained CFDataRef)pixels;
        }
    }
    return NULL;
}
