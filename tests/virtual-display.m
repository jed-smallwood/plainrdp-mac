/* Gives the Mac a second display, which nobody sees, until it's ended. For
 * tests/app.sh: GitHub's Macs have one display. It uses what macOS has for this
 * but doesn't document, so it's no part of the app.
 *
 *   virtual-display WIDTH HEIGHT */

#import <AppKit/AppKit.h>

@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)rate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property(retain, nonatomic) NSArray* modes;
@property(nonatomic) unsigned int hiDPI;
@end

@interface CGVirtualDisplayDescriptor : NSObject
@property(retain, nonatomic) dispatch_queue_t queue;
@property(retain, nonatomic) NSString* name;
@property(nonatomic) unsigned int maxPixelsWide, maxPixelsHigh, vendorID, productID, serialNum;
@property(nonatomic) CGSize sizeInMillimeters;
@end

@interface CGVirtualDisplay : NSObject
@property(readonly, nonatomic) unsigned int displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor*)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings*)settings;
@end

int main(int argc, char** argv)
{
	if (argc != 3)
		return 2;
	@autoreleasepool
	{
		const unsigned int width = (unsigned int)atoi(argv[1]), height = (unsigned int)atoi(argv[2]);
		CGVirtualDisplayDescriptor* d = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
		d.queue = dispatch_get_main_queue();
		d.name = @"Second Display";
		d.maxPixelsWide = width;
		d.maxPixelsHigh = height;
		d.sizeInMillimeters = CGSizeMake(width / 4.0, height / 4.0);
		d.vendorID = 0x1234;
		d.productID = 0x5678;
		d.serialNum = 1;
		CGVirtualDisplay* display =
		    [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:d];
		CGVirtualDisplaySettings* s = [NSClassFromString(@"CGVirtualDisplaySettings") new];
		s.hiDPI = 0;
		s.modes = @[ [[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:width
			                                                                    height:height
			                                                               refreshRate:60] ];
		if (!display || ![display applySettings:s])
		{
			fprintf(stderr, "no virtual display\n");
			return 1;
		}
		[NSApplication sharedApplication];
		dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
			/* Places count from the top, as the mouse's do. */
			printf("displays");
			for (NSScreen* screen in NSScreen.screens)
			{
				const CGDirectDisplayID number = [screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue];
				const CGRect r = CGDisplayBounds(number);
				printf(" %.0f %.0f %.0f %.0f", r.origin.x, r.origin.y, r.size.width, r.size.height);
			}
			printf("\nseparate spaces %d\n", NSScreen.screensHaveSeparateSpaces);
			fflush(stdout);
		});
		[NSApp run];
	}
	return 0;
}
