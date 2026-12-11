//
//  FlutterSocketConnection.h
//  RCTWebRTC
//
//  Created by Alex-Dan Bumbu on 08/01/2021.
//

#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

@interface FlutterSocketConnection : NSObject

- (instancetype)initWithFilePath:(nonnull NSString*)filePath;
/// Hollow fork: [receiveBufferBytes] > 0 raises SO_RCVBUF on the accepted
/// socket (best effort); 0 keeps the default.
- (instancetype)initWithFilePath:(nonnull NSString*)filePath
              receiveBufferBytes:(int)receiveBufferBytes;
- (void)openWithStreamDelegate:(id<NSStreamDelegate>)streamDelegate;
- (void)close;

@end

NS_ASSUME_NONNULL_END
