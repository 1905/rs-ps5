// Framework calls unavailable in GPUI. No application or gallery state lives here.
#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>
#import <Security/Security.h>
#import <AVFoundation/AVFoundation.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

int32_t ps5_legacy(bool interactive, uint8_t **bytes, size_t *len) {
    @autoreleasepool {
        NSMutableDictionary *query = [@{
            (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
            (__bridge id)kSecAttrService: @"ps5-captures",
            (__bridge id)kSecAttrAccount: @"tokens",
            (__bridge id)kSecReturnData: @YES,
            (__bridge id)kSecMatchLimit: (__bridge id)kSecMatchLimitOne
        } mutableCopy];
        Boolean prevInteraction = true;
        BOOL restoreInteraction = NO;
        if (!interactive) {
            // Only CLI/headless processes disable legacy keychain UI.
            #pragma clang diagnostic push
            #pragma clang diagnostic ignored "-Wdeprecated-declarations"
            if (SecKeychainGetUserInteractionAllowed(&prevInteraction) == errSecSuccess && prevInteraction) {
                if (SecKeychainSetUserInteractionAllowed(false) != errSecSuccess)
                    return errSecInteractionNotAllowed;
                restoreInteraction = YES;
            }
            query[(__bridge id)kSecUseAuthenticationUI] = (__bridge id)kSecUseAuthenticationUIFail;
            #pragma clang diagnostic pop
        }
        CFTypeRef result = NULL;
        OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &result);
        if (restoreInteraction) {
            #pragma clang diagnostic push
            #pragma clang diagnostic ignored "-Wdeprecated-declarations"
            SecKeychainSetUserInteractionAllowed(prevInteraction);
            #pragma clang diagnostic pop
        }
        id object = CFBridgingRelease(result);
        if (status != errSecSuccess) return status;
        if (![object isKindOfClass:[NSData class]]) return errSecDecode;
        NSData *data = (NSData *)object;
        *len = data.length;
        *bytes = malloc(*len > 0 ? *len : 1);
        if (!*bytes) return errSecAllocate;
        if (*len > 0) [data getBytes:*bytes length:*len];
        return 0;
    }
}

typedef void (*LoginCallback)(void *, const char *);
@interface CaptureLogin : NSObject<NSWindowDelegate>
@property(nonatomic,strong) NSWindow *panel;
@property(nonatomic,strong) WKWebView *web;
@property(nonatomic,strong) NSTimer *timer;
@property(nonatomic) LoginCallback callback;
@property(nonatomic) void *state;
@end

static CaptureLogin *loginPanel;

void ps5_close_window(void) {
    // Capture the active window on the main thread before deferring performClose:,
    // so focus changes don't close a different window.
    NSWindow *target = [NSThread isMainThread] ? NSApp.keyWindow : nil;
    dispatch_async(dispatch_get_main_queue(), ^{
        NSWindow *window = target ?: NSApp.keyWindow;
        [window performClose:nil];
    });
}

@implementation CaptureLogin
- (void)finish:(NSString *)value {
    if (!_callback) return;
    LoginCallback callback = _callback;
    _callback = NULL;
    [_timer invalidate];
    [_web stopLoading];
    _panel.delegate = nil;
    [_panel close];
    callback(_state, value.UTF8String);
    loginPanel = nil;
}
- (void)windowWillClose:(NSNotification *)note {
    _panel = nil;
    [self finish:nil];
}
- (void)poll:(NSTimer *)timer {
    __weak CaptureLogin *weakSelf = self;
    [_web.configuration.websiteDataStore.httpCookieStore getAllCookies:^(NSArray<NSHTTPCookie *> *cookies) {
        for (NSHTTPCookie *cookie in cookies) {
            NSString *domain = cookie.domain.lowercaseString;
            if (([domain isEqual:@"sony.com"] || [domain hasSuffix:@".sony.com"]) &&
                [cookie.name isEqual:@"npsso"] && cookie.value.length > 0) {
                [weakSelf finish:cookie.value];
                return;
            }
        }
    }];
}
@end

void ps5_login(LoginCallback callback, void *state) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (loginPanel) { callback(state, NULL); return; }
        CaptureLogin *login = loginPanel = [CaptureLogin new];
        login.callback = callback;
        login.state = state;
        NSRect rect = NSMakeRect(0,0,460,680);
        NSWindow *panel = [[NSWindow alloc] initWithContentRect:rect
            styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskResizable
            backing:NSBackingStoreBuffered defer:NO];
        panel.releasedWhenClosed = NO;
        panel.title = @"Sign in to PlayStation Network";
        panel.delegate = login;
        login.panel = panel;
        WKWebViewConfiguration *config = [WKWebViewConfiguration new];
        config.websiteDataStore = [WKWebsiteDataStore nonPersistentDataStore];
        login.web = [[WKWebView alloc] initWithFrame:rect configuration:config];
        panel.contentView = login.web;
        [panel center];
        [panel makeKeyAndOrderFront:nil];
        [panel makeFirstResponder:login.web];
        [login.web loadRequest:[NSURLRequest requestWithURL:
            [NSURL URLWithString:@"https://id.sonyentertainmentnetwork.com/id/management_ca/"]]];
        login.timer = [NSTimer scheduledTimerWithTimeInterval:1 target:login selector:@selector(poll:)
            userInfo:nil repeats:YES];
    });
}

static NSURL *fileURL(const char *path) {
    return [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
}
@interface CaptureDrag : NSObject<NSDraggingSource>
@end
@implementation CaptureDrag
- (NSDragOperation)draggingSession:(NSDraggingSession *)session sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    return NSDragOperationCopy;
}
@end

void ps5_drag(const char *path) {
    NSEvent *event = NSApp.currentEvent;
    if (event.type != NSEventTypeLeftMouseDragged) return;
    NSView *view = event.window.contentView;
    NSURL *url = fileURL(path);
    if (!view || !url) return;
    NSPoint pos = [view convertPoint:event.locationInWindow fromView:nil];
    NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:url];
    NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:url.path];
    [item setDraggingFrame:NSMakeRect(pos.x-24,pos.y-24,48,48) contents:icon];
    static CaptureDrag *source;
    if (!source) source = [CaptureDrag new];
    [view beginDraggingSessionWithItems:@[item] event:event source:source];
}

// Synchronous AVFoundation and ImageIO calls are confined to background workers.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
double ps5_preview(const char *path, const char *dest, bool video) {
    @autoreleasepool {
        NSURL *srcURL = fileURL(path);
        NSURL *destURL = fileURL(dest);
        if (!srcURL || !destURL) return 0;
        CGImageRef image = NULL;
        double seconds = 0;
        if (video) {
            AVURLAsset *asset = [AVURLAsset URLAssetWithURL:srcURL options:nil];
            seconds = CMTimeGetSeconds(asset.duration);
            if (!isfinite(seconds) || seconds<0) seconds = 0;
            AVAssetImageGenerator *generator = [AVAssetImageGenerator assetImageGeneratorWithAsset:asset];
            generator.appliesPreferredTrackTransform = YES;
            generator.maximumSize = CGSizeMake(768,432);
            image = [generator copyCGImageAtTime:CMTimeMakeWithSeconds(MIN(3,seconds/2),600)
                actualTime:NULL error:NULL];
            if (!image && seconds > 0) {
                image = [generator copyCGImageAtTime:kCMTimeZero actualTime:NULL error:NULL];
            }
        } else {
            CGImageSourceRef src = CGImageSourceCreateWithURL((__bridge CFURLRef)srcURL, NULL);
            if (src) {
                NSDictionary *options = @{
                    (__bridge id)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
                    (__bridge id)kCGImageSourceCreateThumbnailWithTransform: @YES,
                    (__bridge id)kCGImageSourceThumbnailMaxPixelSize: @768
                };
                image = CGImageSourceCreateThumbnailAtIndex(src,0,(__bridge CFDictionaryRef)options);
                CFRelease(src);
            }
        }
        if (image) {
            CGImageDestinationRef out = CGImageDestinationCreateWithURL((__bridge CFURLRef)destURL,
                (__bridge CFStringRef)UTTypeJPEG.identifier,1,NULL);
            if (out) {
                CGImageDestinationAddImage(out,image,NULL);
                CGImageDestinationFinalize(out);
                CFRelease(out);
            }
            CGImageRelease(image);
        }
        return seconds;
    }
}

bool ps5_remux(const char *src, const char *dest) {
    @autoreleasepool {
        NSURL *srcURL = fileURL(src);
        NSURL *destURL = fileURL(dest);
        if (!srcURL || !destURL) return false;
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:srcURL options:nil];
        AVAssetExportSession *job = [[AVAssetExportSession alloc] initWithAsset:asset
            presetName:AVAssetExportPresetPassthrough];
        if (!job || ![job.supportedFileTypes containsObject:AVFileTypeMPEG4]) return false;
        job.outputURL = destURL;
        job.outputFileType = AVFileTypeMPEG4;
        job.shouldOptimizeForNetworkUse = YES;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [job exportAsynchronouslyWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
        if (dispatch_semaphore_wait(done,dispatch_time(DISPATCH_TIME_NOW,1200LL*NSEC_PER_SEC))) {
            [job cancelExport];
            [NSFileManager.defaultManager removeItemAtURL:destURL error:nil];
            return false;
        }
        if (job.status != AVAssetExportSessionStatusCompleted) {
            [NSFileManager.defaultManager removeItemAtURL:destURL error:nil];
            return false;
        }
        AVURLAsset *result = [AVURLAsset URLAssetWithURL:destURL options:nil];
        double seconds = CMTimeGetSeconds(result.duration);
        bool ok = result.playable && isfinite(seconds) && seconds>0 && [result tracksWithMediaType:AVMediaTypeVideo].count>0;
        if (!ok) {
            [NSFileManager.defaultManager removeItemAtURL:destURL error:nil];
        }
        return ok;
    }
}
#pragma clang diagnostic pop
