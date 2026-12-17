// The card owns a retained handle on the main thread. Permission callbacks
// use weak handles so closing the card cannot start the microphone later.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <Speech/Speech.h>

typedef NS_ENUM(int, MTVoiceState) {
    MTWaiting = 0, MTRecording, MTFinishing, MTReview, MTDenied,
    MTUnavailable, MTAudioFailure, MTNoResult, MTBusy, MTUnpackaged
};

@interface MTVoiceSession : NSObject
@property(nonatomic) MTVoiceState state;
@property(nonatomic) BOOL tapped;
@property(nonatomic, weak) NSWindow *owner;
@property(nonatomic, copy) NSString *text;
@property(nonatomic, strong) AVAudioEngine *engine;
@property(nonatomic, strong) SFSpeechRecognizer *recognizer;
@property(nonatomic, strong) SFSpeechAudioBufferRecognitionRequest *buffers;
@property(nonatomic, strong) SFSpeechRecognitionTask *task;
- (void)start;
- (void)finish;
- (void)cancel;
@end

static __weak MTVoiceSession *current;

@implementation MTVoiceSession
- (void)stopCapture {
    if (_tapped) {
        [_engine.inputNode removeTapOnBus:0];
        _tapped = NO;
    }
    [_engine stop];
    _engine = nil;
}

- (void)cancel {
    [[NSNotificationCenter defaultCenter] removeObserver:self];
    [self stopCapture];
    [_buffers endAudio];
    [_task cancel];
    _buffers = nil;
    _task = nil;
    _recognizer = nil;
    if (current == self) current = nil;
}

- (void)complete:(MTVoiceState)state {
    _state = state;
    [self cancel];
}

- (void)leftWindow:(NSNotification *)notification {
    [self finish];
}

- (void)finish {
    if (_state != MTRecording || current != self) return;
    _state = MTFinishing;
    [self stopCapture];
    [_buffers endAudio];
    _buffers = nil;
    __weak MTVoiceSession *weakSelf = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        MTVoiceSession *s = weakSelf;
        if (s && current == s && s.state == MTFinishing)
            [s complete:s.text.length ? MTReview : MTNoResult];
    });
}

- (void)start {
    if (_state != MTWaiting || current != self) return;
    if (!_owner || _owner != NSApp.keyWindow || !NSApp.isActive) {
        [self complete:MTDenied];
        return;
    }
    if (!_recognizer.isAvailable || !_recognizer.supportsOnDeviceRecognition) {
        [self complete:MTUnavailable];
        return;
    }
    __weak MTVoiceSession *weakSelf = self;
    @try {
        _engine = [AVAudioEngine new];
        AVAudioInputNode *node = _engine.inputNode;
        AVAudioFormat *format = [node outputFormatForBus:0];
        if (!format || format.sampleRate <= 0 || format.channelCount == 0) {
            [self complete:MTAudioFailure];
            return;
        }
        SFSpeechAudioBufferRecognitionRequest *buffers = [SFSpeechAudioBufferRecognitionRequest new];
        _buffers = buffers;
        buffers.requiresOnDeviceRecognition = YES;
        buffers.shouldReportPartialResults = YES;
        _task = [_recognizer recognitionTaskWithRequest:buffers resultHandler:^(SFSpeechRecognitionResult *result, NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                MTVoiceSession *s = weakSelf;
                if (!s || current != s || (s.state != MTRecording && s.state != MTFinishing)) return;
                if (result.bestTranscription.formattedString.length)
                    s.text = result.bestTranscription.formattedString;
                if (result.isFinal || error) [s complete:s.text.length ? MTReview : MTNoResult];
            });
        }];
        if (!_task) {
            [self complete:MTUnavailable];
            return;
        }
        [node installTapOnBus:0 bufferSize:1024 format:format block:^(AVAudioPCMBuffer *buffer, AVAudioTime *when) {
            (void)when;
            [buffers appendAudioPCMBuffer:buffer];
        }];
        _tapped = YES;
        [_engine prepare];
        if (![_engine startAndReturnError:NULL]) {
            [self complete:MTAudioFailure];
            return;
        }
        _state = MTRecording;
        [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(leftWindow:)
            name:NSWindowDidResignKeyNotification object:_owner];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            [weakSelf finish];
        });
    } @catch (NSException *exception) {
        [self complete:MTAudioFailure];
    }
}
@end

void *matou_voice_begin(int english) {
    MTVoiceSession *session = [MTVoiceSession new];
    session.owner = NSApp.keyWindow;
    if (current) {
        session.state = MTBusy;
    } else if (![NSBundle.mainBundle objectForInfoDictionaryKey:@"NSMicrophoneUsageDescription"] ||
               ![NSBundle.mainBundle objectForInfoDictionaryKey:@"NSSpeechRecognitionUsageDescription"]) {
        session.state = MTUnpackaged;
    } else if (@available(macOS 10.15, *)) {
        session.recognizer = [[SFSpeechRecognizer alloc] initWithLocale:
            [NSLocale localeWithLocaleIdentifier:english ? @"en-US" : @"zh-CN"]];
        if (!session.recognizer.supportsOnDeviceRecognition) {
            session.state = MTUnavailable;
        } else {
            current = session;
            __weak MTVoiceSession *weakSession = session;
            [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus status) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    MTVoiceSession *s = weakSession;
                    if (!s || s != current) return;
                    if (status != SFSpeechRecognizerAuthorizationStatusAuthorized) {
                        [s complete:MTDenied];
                        return;
                    }
                    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL allowed) {
                        dispatch_async(dispatch_get_main_queue(), ^{
                            MTVoiceSession *active = weakSession;
                            if (!active || active != current) return;
                            if (allowed) [active start];
                            else [active complete:MTDenied];
                        });
                    }];
                });
            }];
        }
    } else {
        session.state = MTUnavailable;
    }
    return (__bridge_retained void *)session;
}

// The UTF-8 pointer is borrowed until the next main loop iteration.
int matou_voice_read(void *handle, const char **text) {
    MTVoiceSession *s = (__bridge MTVoiceSession *)handle;
    *text = s.text.UTF8String;
    return s.state;
}
void matou_voice_finish(void *handle) {
    [(__bridge MTVoiceSession *)handle finish];
}
void matou_voice_release(void *handle) {
    MTVoiceSession *s = (__bridge_transfer MTVoiceSession *)handle;
    [s cancel];
}
