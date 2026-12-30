// Trial 1, first question: is there a Metal device outside a simulator, and does CARenderer draw with it?
// metal OUT.png   prints the device, then draws a red layer with a blurred shadow through CARenderer.
#import <IOSurface/IOSurfaceRef.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <xpc/xpc.h>
#import <mach/mach.h>
extern xpc_object_t surfaceXPC(IOSurfaceRef) __asm("_IOSurfaceCreateXPCObject");
extern mach_port_t surfacePort(IOSurfaceRef) __asm("_IOSurfaceCreateMachPort");
int main(int argc, char **argv) {
  @autoreleasepool {
    double t0 = CACurrentMediaTime();
    id<MTLDevice> d = MTLCreateSystemDefaultDevice();
    fprintf(stderr, "metal: device %s after %.0f ms\n", d.name.UTF8String ?: "none", (CACurrentMediaTime() - t0) * 1000);
    IOSurfaceRef sf = IOSurfaceCreate((__bridge CFDictionaryRef)@{@"IOSurfaceWidth": @64, @"IOSurfaceHeight": @64, @"IOSurfaceBytesPerElement": @4, @"IOSurfacePixelFormat": @(0x42475241)});
    fprintf(stderr, "metal: surface %p id %u port 0x%x xpc %p\n", sf, sf ? IOSurfaceGetID(sf) : 0, sf ? surfacePort(sf) : 0, sf ? (__bridge void *)surfaceXPC(sf) : NULL);
    if (!d) return 3;
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:300 height:200 mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead; td.storageMode = MTLStorageModePrivate;
    id<MTLTexture> tex = [d newTextureWithDescriptor:td];
    id<MTLCommandQueue> q = [d newCommandQueue];
    CALayer *root = [CALayer layer], *box = [CALayer layer];
    root.frame = CGRectMake(0, 0, 300, 200); root.backgroundColor = UIColor.whiteColor.CGColor;
    box.frame = CGRectMake(40, 30, 100, 60); box.backgroundColor = UIColor.redColor.CGColor; box.cornerRadius = 12;
    box.shadowOpacity = 0.8; box.shadowRadius = 10; box.shadowOffset = CGSizeMake(0, 12); [root addSublayer:box];
    CARenderer *r = [CARenderer rendererWithMTLTexture:tex options:@{@"kCARendererMetalCommandQueue": q}];
    fprintf(stderr, "metal: renderer %s\n", [r description].UTF8String);
    r.layer = root; r.bounds = root.bounds; [CATransaction flush];
    [r beginFrameAtTime:CACurrentMediaTime() timeStamp:NULL]; [r addUpdateRect:r.bounds]; [r render]; [r endFrame];
    id<MTLBuffer> buf = [d newBufferWithLength:300 * 200 * 4 options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> c = [q commandBuffer]; id<MTLBlitCommandEncoder> b = [c blitCommandEncoder];
    [b copyFromTexture:tex sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(300, 200, 1) toBuffer:buf destinationOffset:0 destinationBytesPerRow:1200 destinationBytesPerImage:240000];
    [b endEncoding]; [c commit]; [c waitUntilCompleted];
    fprintf(stderr, "metal: command status %ld %s\n", (long)c.status, c.error.description.UTF8String ?: "");
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef g = CGBitmapContextCreate(buf.contents, 300, 200, 8, 1200, cs, kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst);
    [UIImagePNGRepresentation([UIImage imageWithCGImage:CGBitmapContextCreateImage(g)]) writeToFile:@(argv[1]) atomically:YES];
    fprintf(stderr, "metal: wrote %s, %.0f ms in all\n", argv[1], (CACurrentMediaTime() - t0) * 1000);
  }
}
