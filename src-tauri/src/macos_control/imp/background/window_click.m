// A visual click is an explicit last resort for content with no usable AX
// action. There is no path to a global tap, cursor warp or application launch.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>

// Build both halves before dispatch. A remote window has no NSWindow in this
// process. AppKit serializes a top-left window-local location into the packet,
// flipping the supplied Y around the primary display height. Reject any other
// conversion. CGEventSetLocation would erase the receiver's local location.
static CGEventRef copyPhase(CGWindowID number, CGPoint point, BOOL up) {
    CGFloat height = CGRectGetHeight(CGDisplayBounds(CGMainDisplayID()));
    if (!isfinite(height) || height <= 0) return NULL;
    NSEvent *event = [NSEvent mouseEventWithType:up ? NSEventTypeLeftMouseUp : NSEventTypeLeftMouseDown
        location:NSMakePoint(point.x, height - point.y) modifierFlags:0
        timestamp:NSProcessInfo.processInfo.systemUptime windowNumber:number context:nil
        eventNumber:1 clickCount:1 pressure:up ? 0 : 1];
    if (!event.CGEvent || event.windowNumber != number) return NULL;
    CGEventRef packet = CGEventCreateCopy(event.CGEvent);
    if (!packet) return NULL;
    CGEventSetFlags(packet, 0);
    CGEventSetIntegerValueField(packet, kCGMouseEventWindowUnderMousePointer, number);
    CGEventSetIntegerValueField(packet, kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent, number);
    if (!CGPointEqualToPoint(CGEventGetLocation(packet), point) ||
        [NSEvent eventWithCGEvent:packet].windowNumber != number) {
        CFRelease(packet);
        return NULL;
    }
    return packet;
}

static BOOL matchesTarget(pid_t pid, CGWindowID number, CGRect frame, NSString *title) {
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, number));
    if (windows.count != 1) return NO;
    NSDictionary *item = windows.firstObject;
    CGRect actual;
    NSDictionary *bounds = item[(id)kCGWindowBounds];
    if (!bounds || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &actual))
        return NO;
    return [item[(id)kCGWindowNumber] unsignedIntValue] == number &&
           [item[(id)kCGWindowOwnerPID] intValue] == pid &&
           [item[(id)kCGWindowIsOnscreen] boolValue] &&
           [item[(id)kCGWindowName] isEqualToString:title] && CGRectEqualToRect(frame, actual);
}

// A successful return means submitted only. PostToPid has no acknowledgment.
int HAVisualWindowClick(pid_t pid, CGWindowID number, CFStringRef title, double x, double y,
                        double width, double height, double localX, double localY) {
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            if (pid <= 0 || pid == getpid() || !number || !title || !CGPreflightPostEventAccess() ||
                !CGPreflightScreenCaptureAccess() ||
                !(localX >= 4 && localX < width - 4 && localY >= 40 && localY < height - 4)) return 0;
            CGRect frame = CGRectMake(x, y, width, height);
            CGPoint local = CGPointMake(localX, localY);
            CGEventRef down = copyPhase(number, local, NO);
            CGEventRef up = copyPhase(number, local, YES);
            NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
            BOOL ready = down && up && app && matchesTarget(pid, number, frame, (__bridge NSString *)title)
                && !app.terminated && !app.active && !app.hidden;
            if (ready) {
                CGEventPostToPid(pid, down);
                CGEventPostToPid(pid, up);
            }
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            return ready ? 1 : 0;
        }
    }
    return 0;
}
