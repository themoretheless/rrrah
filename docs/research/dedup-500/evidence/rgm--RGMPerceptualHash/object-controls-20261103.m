#import <Cocoa/Cocoa.h>
#import "PHNormalizedImage.h"
#import "PHUtility.h"
int main(void) {
 @autoreleasepool {
  NSImage *source = [[NSImage alloc] initWithSize:NSMakeSize(4, 4)];
  PHNormalizedImage *normalized = [[PHNormalizedImage alloc] initWithSourceImage:source];
  normalized.size = NSMakeSize(512,512);
  NSData *bytes = [NSData dataWithBytes:"\x00\x7f\xff" length:3];
  printf("{\"source_identity_preserved\":%s,\"normalized_image_is_nil\":%s,\"size_setter_works\":%s,\"hex_encoder\":\"%s\",\"hex_decoder_is_nil\":%s}\n",
    normalized.sourceImage == source ? "true":"false",
    normalized.image == nil ? "true":"false",
    NSEqualSizes(normalized.size, NSMakeSize(512,512)) ? "true":"false",
    ph_NSDataToHexString(bytes),ph_HexStringToNSData("007fff")==nil ? "true":"false");
 }
 return 0;
}
