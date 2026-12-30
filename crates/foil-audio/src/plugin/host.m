#import <AppKit/AppKit.h>
#import <AudioToolbox/AudioToolbox.h>
#import <AVFAudio/AVFAudio.h>
#import <CoreAudioKit/AUViewController.h>
#import <libkern/OSByteOrder.h>

#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

enum {
    Control = 1, InputPCM = 2, OutputPCM = 3, InputMIDI = 4, InputParameters = 5,
    ControlLimit = 64 * 1024 * 1024, StateLimit = ControlLimit / 4 * 3 - 1024, PresetStateLimit = 32 * 1024 * 1024,
    PCMHeader = 28, MIDIHeader = PCMHeader + 4, MIDIEventSize = 7, MIDIEventLimit = 4096,
    ParameterHeader = PCMHeader + 4, ParameterSize = 24, ParameterLimit = 8192,
    FrameLimit = 65536, ProtocolVersion = 6,
};
static const uint64_t ExactFrameLimit = UINT64_C(1) << 53;

static BOOL transfer(int fd, void *data, size_t length, BOOL writing) {
    uint8_t *bytes = data;
    while (length > 0) {
        ssize_t moved = writing ? write(fd, bytes, length) : read(fd, bytes, length);
        if (moved < 0 && errno == EINTR) continue;
        if (moved <= 0) return NO;
        bytes += moved;
        length -= (size_t)moved;
    }
    return YES;
}

static BOOL receive_header(int fd, uint8_t *kind, uint32_t *length) {
    uint8_t header[5];
    if (!transfer(fd, header, sizeof(header), NO)) return NO;
    uint32_t size = OSReadLittleInt32(header, 0);
    if (size < 2 || size > ControlLimit) return NO;
    *kind = header[4];
    *length = size - 1;
    return YES;
}

static BOOL send_frame(int fd, uint8_t kind, const void *bytes, uint32_t length) {
    uint8_t header[5];
    OSWriteLittleInt32(header, 0, length + 1);
    header[4] = kind;
    return transfer(fd, header, sizeof(header), YES) && transfer(fd, (void *)bytes, length, YES);
}

static BOOL uint_value(id object, uint64_t *value) {
    if (![object isKindOfClass:NSNumber.class] ||
        CFGetTypeID((__bridge CFTypeRef)object) == CFBooleanGetTypeID() ||
        strchr("fd", [object objCType][0]) || [object compare:@0] == NSOrderedAscending) return NO;
    *value = [object unsignedLongLongValue];
    return YES;
}

static BOOL float_value(id object, double *value) {
    if (![object isKindOfClass:NSNumber.class] ||
        CFGetTypeID((__bridge CFTypeRef)object) == CFBooleanGetTypeID()) return NO;
    *value = [object doubleValue];
    return isfinite(*value);
}

static BOOL is_bool(id object) {
    return object && CFGetTypeID((__bridge CFTypeRef)object) == CFBooleanGetTypeID();
}

static NSDictionary *failure(NSString *code, NSString *detail, NSNumber *unit) {
    return @{@"code": code, @"detail": detail, @"unit": unit ?: NSNull.null};
}

static NSDictionary *unit_failure(NSString *detail, NSUInteger unit) {
    return failure(@"unit", detail, @(unit));
}

static BOOL authorization_status(OSStatus status) {
    return status == kAudioUnitErr_Unauthorized;
}

static NSDictionary *plugin_error(NSError *error, NSString *fallback, NSUInteger unit) {
    BOOL authorization = NO;
    for (NSError *cause = error; cause; cause = cause.userInfo[NSUnderlyingErrorKey]) {
        if ([cause.domain isEqualToString:NSOSStatusErrorDomain] && authorization_status((OSStatus)cause.code)) {
            authorization = YES;
            break;
        }
    }
    return failure(authorization ? @"authorization" : @"unit", error.localizedDescription ?: fallback, @(unit));
}

static BOOL send_control(int fd, NSString *op, NSNumber *request, id result, NSDictionary *error) {
    NSDictionary *reply = error ? @{@"op": @"error", @"request_id": request, @"error": error}
                                : @{@"op": op, @"request_id": request, @"result": result ?: NSNull.null};
    NSData *json = [NSJSONSerialization dataWithJSONObject:reply options:0 error:nil];
    if (!json || json.length >= ControlLimit) {
        reply = @{@"op": @"error", @"request_id": request,
                  @"error": failure(@"request", @"Audio Unit response exceeds the control limit", nil)};
        json = [NSJSONSerialization dataWithJSONObject:reply options:0 error:nil];
    }
    return json && send_frame(fd, Control, json.bytes, (uint32_t)json.length);
}

static NSDictionary *read_control(int fd, uint32_t length) {
    NSMutableData *bytes = [NSMutableData dataWithLength:length];
    if (!transfer(fd, bytes.mutableBytes, length, NO)) return nil;
    id json = [NSJSONSerialization JSONObjectWithData:bytes options:0 error:nil];
    return [json isKindOfClass:NSDictionary.class] ? json : nil;
}

static BOOL connected_socket(int fd) {
    struct sockaddr_un local, peer;
    socklen_t localSize = sizeof(local), peerSize = sizeof(peer);
    int type, one = 1;
    socklen_t size = sizeof(type);
    uid_t uid;
    gid_t gid;
    return !getsockname(fd, (struct sockaddr *)&local, &localSize) && local.sun_family == AF_UNIX &&
           !getpeername(fd, (struct sockaddr *)&peer, &peerSize) && peer.sun_family == AF_UNIX &&
           !getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &size) && type == SOCK_STREAM &&
           !getpeereid(fd, &uid, &gid) && uid == geteuid() &&
           !setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
}

static NSDictionary *wire_description(AudioComponentDescription description) {
    return @{@"component_type": @(description.componentType), @"subtype": @(description.componentSubType),
             @"manufacturer": @(description.componentManufacturer)};
}

static BOOL read_description(id object, AudioComponentDescription *description) {
    if (![object isKindOfClass:NSDictionary.class]) return NO;
    uint64_t type, subtype, maker;
    if (!uint_value(object[@"component_type"], &type) ||
        (type != kAudioUnitType_Effect && type != kAudioUnitType_MusicEffect && type != kAudioUnitType_MusicDevice) ||
        !uint_value(object[@"subtype"], &subtype) || !subtype || subtype > UINT32_MAX ||
        !uint_value(object[@"manufacturer"], &maker) || !maker || maker > UINT32_MAX) return NO;
    *description = (AudioComponentDescription){(UInt32)type, (UInt32)subtype, (UInt32)maker, 0, 0};
    return YES;
}

static BOOL same_description(AudioComponentDescription a, AudioComponentDescription b) {
    return a.componentType == b.componentType && a.componentSubType == b.componentSubType &&
           a.componentManufacturer == b.componentManufacturer;
}

static NSString *describe(AudioComponentDescription description) {
    return [NSString stringWithFormat:@"%08x/%08x/%08x", description.componentType,
                                      description.componentSubType, description.componentManufacturer];
}

static void enumerate_type(OSType type, UInt32 inputChannels, NSMutableArray *items) {
    AVAudioUnitComponentManager *manager = AVAudioUnitComponentManager.sharedAudioUnitComponentManager;
    AudioComponentDescription query = {.componentType = type};
    for (AVAudioUnitComponent *component in [manager componentsMatchingDescription:query]) {
        [items addObject:@{@"description": wire_description(component.audioComponentDescription),
                           @"name": component.name ?: @"", @"manufacturer_name": component.manufacturerName ?: @"",
                           @"version": @(component.version),
                           @"stereo": @([component supportsNumberInputChannels:inputChannels outputChannels:2])}];
    }
}

static NSArray *enumerate(BOOL instrument) {
    NSMutableArray *items = [NSMutableArray array];
    if (instrument) enumerate_type(kAudioUnitType_MusicDevice, 0, items);
    else {
        enumerate_type(kAudioUnitType_Effect, 2, items);
        enumerate_type(kAudioUnitType_MusicEffect, 2, items);
    }
    return items;
}

typedef struct {
    BOOL known, moving, recording, cycling, changed;
    double anchor, timeline, tempo, beat, bar, cycleStart, cycleEnd;
    uint32_t numerator, denominator, nextBeat;
} Transport;

typedef struct {
    float *planes[2][2];
    float *input[2];
    // The sidechain of a keyed chain, and the width of the side bus of the unit being rendered.
    float *side[2];
    uint32_t sideChannels;
    // Parameter values for the block being rendered, as read_parameters checked them.
    const uint8_t *values;
    uint32_t valueCount;
    double position, rate;
    uint32_t frames;
    BOOL discontinuity;
    Transport transport;
} RenderContext;

static BOOL read_transport(id args, Transport *context) {
    if (args == NSNull.null) {
        *context = (Transport){0};
        return YES;
    }
    if (![args isKindOfClass:NSDictionary.class]) return NO;
    uint64_t anchor, timeline, barNumber, nextBeat, numerator, denominator;
    Transport value = {.known = YES};
    if (!uint_value(args[@"anchor_frame"], &anchor) || anchor > ExactFrameLimit ||
        !uint_value(args[@"timeline_frame"], &timeline) || timeline > ExactFrameLimit ||
        !uint_value(args[@"bar_number"], &barNumber) || barNumber > ExactFrameLimit ||
        !uint_value(args[@"next_beat_frames"], &nextBeat) || nextBeat > UINT32_MAX ||
        !uint_value(args[@"numerator"], &numerator) || numerator < 1 || numerator > UINT32_MAX ||
        !uint_value(args[@"denominator"], &denominator) || denominator < 1 || denominator > UINT32_MAX ||
        (denominator & (denominator - 1)) != 0 ||
        !float_value(args[@"tempo_bpm"], &value.tempo) || value.tempo <= 0 ||
        !float_value(args[@"beat"], &value.beat) || !float_value(args[@"bar_start_beat"], &value.bar) ||
        !is_bool(args[@"moving"]) || !is_bool(args[@"recording"]) || !is_bool(args[@"changed"])) return NO;
    id cycle = args[@"cycle"];
    id cycleFrames = args[@"cycle_frames"];
    if ((cycle == NSNull.null) != (cycleFrames == NSNull.null)) return NO;
    if (cycle != NSNull.null) {
        uint64_t first, end;
        if (![cycleFrames isKindOfClass:NSArray.class] || [cycleFrames count] != 2 ||
            !uint_value(cycleFrames[0], &first) || !uint_value(cycleFrames[1], &end) ||
            first >= end || end > ExactFrameLimit) return NO;
        if (![cycle isKindOfClass:NSArray.class] || [cycle count] != 2 ||
            !float_value(cycle[0], &value.cycleStart) || !float_value(cycle[1], &value.cycleEnd) ||
            value.cycleStart >= value.cycleEnd) return NO;
        value.cycling = YES;
    }
    value.anchor = (double)anchor;
    value.timeline = (double)timeline;
    value.nextBeat = (uint32_t)nextBeat;
    value.numerator = (uint32_t)numerator;
    value.denominator = (uint32_t)denominator;
    value.moving = [args[@"moving"] boolValue];
    value.recording = [args[@"recording"] boolValue];
    value.changed = [args[@"changed"] boolValue];
    *context = value;
    return YES;
}

// Samples the song has moved from the transport's anchor to the block being rendered.
static double moved_frames(const RenderContext *context) {
    return context->transport.moving ? context->position - context->transport.anchor : 0.0;
}

static void install_context(AUAudioUnit *unit, RenderContext *context) {
    unit.musicalContextBlock = ^BOOL(double *tempo, double *numerator, NSInteger *denominator,
                                    double *beat, NSInteger *nextBeat, double *bar) {
        Transport value = context->transport;
        if (!value.known) return NO;
        double samplesPerBeat = context->rate * 60.0 / value.tempo;
        double moved = moved_frames(context);
        double position = value.beat + moved / samplesPerBeat;
        if (!isfinite(position) || samplesPerBeat <= 0 || !isfinite(samplesPerBeat)) return NO;
        double measureBeats = (double)value.numerator * 4.0 / value.denominator;
        if (tempo) *tempo = value.tempo;
        if (numerator) *numerator = value.numerator;
        if (denominator) *denominator = value.denominator;
        if (beat) *beat = position;
        if (nextBeat) {
            // The map gave the first beat after the anchor; later beats of this run keep its tempo.
            double offset = moved <= value.nextBeat ? value.nextBeat - moved
                                                    : (ceil(position) - position) * samplesPerBeat;
            if (offset >= (double)NSIntegerMax) return NO;
            *nextBeat = (NSInteger)llround(offset);
        }
        if (bar) *bar = value.bar + floor((position - value.bar) / measureBeats) * measureBeats;
        return YES;
    };
    unit.transportStateBlock = ^BOOL(AUHostTransportStateFlags *flags, double *position,
                                     double *cycleStart, double *cycleEnd) {
        Transport value = context->transport;
        if (flags) {
            *flags = 0;
            if (context->discontinuity || value.changed) *flags |= AUHostTransportStateChanged;
            if (!value.known || value.moving) *flags |= AUHostTransportStateMoving;
            if (value.recording) *flags |= AUHostTransportStateRecording;
            if (value.cycling) *flags |= AUHostTransportStateCycling;
        }
        if (position) *position = value.known ? value.timeline + moved_frames(context) : context->position;
        if (cycleStart) *cycleStart = value.cycleStart;
        if (cycleEnd) *cycleEnd = value.cycleEnd;
        return YES;
    };
}

#ifdef FOIL_TEST_SUPPORT
// Holds the blocks install_context gives a unit, so a test can call them.
@interface FoilContextProbe : NSObject
@property(nonatomic, copy) AUHostMusicalContextBlock musicalContextBlock;
@property(nonatomic, copy) AUHostTransportStateBlock transportStateBlock;
@end
@implementation FoilContextProbe
@end

// Mirrors plugin::AudioUnitPosition.
typedef struct {
    double tempo, numerator;
    int64_t denominator;
    double beat;
    int64_t nextBeat;
    double bar, sample, cycleStart, cycleEnd;
} FoilTestPosition;

bool foil_au_test_transport(const uint8_t *json, size_t length, double rate, double firstFrame,
                            FoilTestPosition *out) {
    @autoreleasepool {
        id args = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:json length:length] options:0 error:nil];
        RenderContext context = {.rate = rate, .position = firstFrame};
        if (!args || !read_transport(args, &context.transport)) return false;
        FoilContextProbe *probe = [FoilContextProbe new];
        install_context((AUAudioUnit *)(id)probe, &context);
        NSInteger denominator = 0, nextBeat = 0;
        if (!probe.musicalContextBlock(&out->tempo, &out->numerator, &denominator, &out->beat, &nextBeat, &out->bar) ||
            !probe.transportStateBlock(NULL, &out->sample, &out->cycleStart, &out->cycleEnd)) return false;
        out->denominator = denominator;
        out->nextBeat = nextBeat;
        return true;
    }
}
#endif

static NSDictionary *read_state_bytes(NSData *bytes) {
    if (bytes.length < 8 || bytes.length > StateLimit || memcmp(bytes.bytes, "bplist00", 8)) return nil;
    id value = [NSPropertyListSerialization propertyListWithData:bytes options:NSPropertyListImmutable format:NULL error:nil];
    return [value isKindOfClass:NSDictionary.class] ? value : nil;
}

static NSDictionary *state_dictionary(id encoded) {
    if (![encoded isKindOfClass:NSString.class] || [encoded length] > ((StateLimit + 2) / 3) * 4) return nil;
    return read_state_bytes([[NSData alloc] initWithBase64EncodedString:encoded options:0]);
}

static NSData *state_bytes(NSDictionary *state) {
    if (!state) return nil;
    NSData *bytes = [NSPropertyListSerialization dataWithPropertyList:state format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    return bytes.length <= StateLimit ? bytes : nil;
}

@interface FoilEvents : NSObject
@property(nonatomic) NSMutableArray<NSDictionary *> *items;
@property(nonatomic) NSUInteger bytes;
@end
@implementation FoilEvents
- (instancetype)init {
    self = [super init];
    if (self) _items = [NSMutableArray array];
    return self;
}
@end

static void *StateObservation = &StateObservation;
static void *TreeObservation = &TreeObservation;

// A parameter that the blocks move. Its own value waits in FoilUnit.own.
typedef struct {
    uint64_t address;
    float minimum, maximum;
} Driven;

static int compare_driven(const void *a, const void *b) {
    uint64_t first = ((const Driven *)a)->address, second = ((const Driven *)b)->address;
    return (first > second) - (first < second);
}

static const Driven *find_driven(NSData *driven, uint64_t address) {
    Driven key = {.address = address};
    return driven.length ? bsearch(&key, driven.bytes, driven.length / sizeof(Driven), sizeof(Driven), compare_driven) : NULL;
}

typedef enum { InstrumentUnused, InstrumentRendering, InstrumentPresets } InstrumentUsage;

@interface FoilUnit : NSObject <NSWindowDelegate>
@property(nonatomic) AUAudioUnit *audio;
@property(nonatomic, copy) AURenderBlock render;
@property(nonatomic, copy) AUScheduleMIDIEventBlock scheduleMIDI;
@property(nonatomic, copy) AUScheduleParameterBlock scheduleParameter;
// Sorted Driven records, replaced as a whole while no block is rendering.
@property(atomic) NSData *driven;
// Parameters driven until recently. Observers hear of scheduled values a little later.
@property(atomic) NSData *released;
@property(nonatomic) NSTimeInterval releasedUntil;
// What the driven parameters are without the values from the blocks. Main thread only.
@property(nonatomic) NSMutableDictionary<NSNumber *, NSNumber *> *own;
@property(nonatomic) BOOL instrument;
// The chain brings a sidechain for this unit.
@property(nonatomic) BOOL keyed;
// The second input bus is one that a sidechain can feed.
@property(nonatomic) BOOL hasSidechain;
// The width of that bus while it is enabled, or 0.
@property(nonatomic) UInt32 sideChannels;
// The render and editor sockets race to claim a previously unused instrument.
@property(nonatomic) InstrumentUsage instrumentUsage;
@property(nonatomic) NSUInteger index;
@property(nonatomic, copy) NSString *name;
@property(nonatomic, weak) FoilEvents *events;
@property(nonatomic) NSDictionary *factoryState;
@property(nonatomic) NSDictionary *baseline;
// Settings differ with every curve, so while blocks move parameters a change must have been
// reported, or show in a value that no block moves.
@property(nonatomic) NSDictionary<NSNumber *, NSNumber *> *stillBaseline;
@property(nonatomic) uint64_t reported;
@property(nonatomic) AVAudioFormat *format;
@property(nonatomic) AUAudioFrameCount maxFrames;
// The native view stays mounted until the instance is retired. Some AUs
// return the controller only once, and reparenting it can corrupt its UI.
@property(nonatomic) NSPanel *panel;
@property(nonatomic) NSTimer *timer;
@property(nonatomic) NSMutableSet<NSNumber *> *touches;
@property(nonatomic) AUParameterTree *tree;
@property(atomic) NSDictionary *snapshotError;
// Protect the externally visible editor state, never the plug-in or AppKit calls.
@property(nonatomic) NSString *panelStatus;
@property(nonatomic) NSDictionary *panelError;
@property(nonatomic) uint64_t panelTicket;
@property(nonatomic) NSTimeInterval panelDeadline;
@property(nonatomic) BOOL dirty;
@property(nonatomic) uint64_t seen;
@property(nonatomic) NSTimeInterval lastChange;
@property(nonatomic) NSMutableDictionary<NSNumber *, NSSlider *> *sliders;
@property(nonatomic) NSMutableDictionary<NSNumber *, NSTextField *> *labels;
- (void)beginObserving;
- (void)stopObserving;
- (void)refresh;
- (NSDictionary *)capture;
- (NSArray<NSNumber *> *)drive:(NSArray<NSNumber *> *)addresses;
- (void)replaceDriven:(NSData *)driven;
- (void)schedule:(const RenderContext *)context;
- (void)lockRender;
- (void)unlockRender;
- (void)closeEditor;
- (void)showEditor:(NSViewController *)controller;
- (void)restored;
@end

@interface FoilSlider : NSSlider
@property(nonatomic, weak) FoilUnit *unit;
@property(nonatomic) uint64_t address;
@end

@implementation FoilSlider
- (void)mouseDown:(NSEvent *)event {
    FoilUnit *unit = self.unit;
    [unit.touches addObject:@(self.address)];
    [super mouseDown:event];
    [unit.touches removeObject:@(self.address)];
    unit.snapshotError = [unit capture];
}
@end

static NSDictionary *timing(FoilUnit *unit) {
    double latency = unit.audio.latency, tail = unit.audio.tailTime;
    if (!isfinite(latency) || latency < 0 || !isfinite(tail) || tail < 0) return nil;
    return @{@"latency_seconds": @(latency), @"tail_seconds": @(tail), @"sidechain": @(unit.hasSidechain)};
}

static BOOL writable(AUParameter *parameter) {
    return (parameter.flags & kAudioUnitParameterFlag_IsWritable) != 0 && parameter.minValue < parameter.maxValue;
}

static BOOL readable(AUParameter *parameter) {
    return (parameter.flags & kAudioUnitParameterFlag_IsReadable) != 0;
}

static BOOL stepped(AUParameter *parameter) {
    switch (parameter.unit) {
        case kAudioUnitParameterUnit_Indexed:
        case kAudioUnitParameterUnit_Boolean:
        case kAudioUnitParameterUnit_MIDINoteNumber:
        case kAudioUnitParameterUnit_MIDIController:
            return YES;
        default:
            return NO;
    }
}

static BOOL automatable(AUParameter *parameter) {
    return writable(parameter) && readable(parameter) && !(parameter.flags & kAudioUnitParameterFlag_NonRealTime) &&
           isfinite(parameter.minValue) && isfinite(parameter.maxValue);
}

static void name_groups(AUParameterGroup *group, NSString *path, NSMutableDictionary<NSNumber *, NSString *> *names) {
    for (AUParameterNode *node in group.children) {
        if ([node isKindOfClass:AUParameterGroup.class]) {
            NSString *name = node.displayName ?: @"";
            name_groups((AUParameterGroup *)node, path.length ? [NSString stringWithFormat:@"%@/%@", path, name] : name, names);
        } else if (path.length) names[@(((AUParameter *)node).address)] = path;
    }
}

static BOOL is_value_list(id object) {
    if (![object isKindOfClass:NSArray.class]) return NO;
    for (id pair in object) {
        uint64_t address;
        double value;
        if (![pair isKindOfClass:NSArray.class] || [pair count] != 2 ||
            !uint_value(pair[0], &address) || !float_value(pair[1], &value)) return NO;
    }
    return YES;
}

static BOOL is_address_list(id object) {
    if (![object isKindOfClass:NSArray.class]) return NO;
    uint64_t address;
    for (id item in object) if (!uint_value(item, &address)) return NO;
    return YES;
}

static void set_value(AUAudioUnit *unit, NSNumber *address, NSNumber *value) {
    AUParameter *parameter = [unit.parameterTree parameterWithAddress:address.unsignedLongLongValue];
    if (parameter && writable(parameter)) {
        parameter.value = fminf(parameter.maxValue, fmaxf(parameter.minValue, value.floatValue));
    }
}

static NSArray *parameters(AUAudioUnit *unit) {
    NSMutableArray *items = [NSMutableArray array];
    NSMutableDictionary<NSNumber *, NSString *> *groups = [NSMutableDictionary dictionary];
    if (unit.parameterTree) name_groups(unit.parameterTree, @"", groups);
    for (AUParameter *parameter in unit.parameterTree.allParameters) {
        if (!isfinite(parameter.minValue) || !isfinite(parameter.maxValue)) continue;
        float value = readable(parameter) ? parameter.value : NAN;
        [items addObject:@{@"address": @(parameter.address), @"name": parameter.displayName ?: @"",
                           @"group": groups[@(parameter.address)] ?: @"", @"automatable": @(automatable(parameter)),
                           @"unit": parameter.unitName ?: @"", @"unit_id": @(parameter.unit),
                           @"minimum": @(parameter.minValue), @"maximum": @(parameter.maxValue),
                           @"step": stepped(parameter) ? @1 : NSNull.null, @"writable": @(writable(parameter)),
                           @"value": isfinite(value) ? @(value) : NSNull.null}];
    }
    return items;
}

@implementation FoilUnit {
    AUParameterObserverToken _valueObserver, _automationObserver;
    _Atomic(uint64_t) _changes;
    _Atomic(bool) _treeChanged;
    os_unfair_lock _rendering;
}

- (void)lockRender { os_unfair_lock_lock(&_rendering); }
- (void)unlockRender { os_unfair_lock_unlock(&_rendering); }

- (void)replaceDriven:(NSData *)driven {
    // The last block that used the previous set has finished once the lock is taken.
    [self lockRender];
    self.driven = driven;
    [self unlockRender];
}

- (void)schedule:(const RenderContext *)context {
    NSData *driven = context->valueCount ? self.driven : nil;
    if (!driven.length) return;
    AUScheduleParameterBlock schedule = self.scheduleParameter;
    const uint8_t *value = context->values + ParameterHeader;
    for (uint32_t i = 0; i < context->valueCount; ++i, value += ParameterSize) {
        if (OSReadLittleInt32(value, 0) != self.index) continue;
        const Driven *parameter = find_driven(driven, OSReadLittleInt64(value, 8));
        if (!parameter) continue;
        uint64_t bits = OSReadLittleInt64(value, 16);
        double plain;
        memcpy(&plain, &bits, sizeof(plain));
        schedule((AUEventSampleTime)context->position + OSReadLittleInt32(value, 4), 0, parameter->address,
                 fminf(parameter->maximum, fmaxf(parameter->minimum, (float)plain)));
    }
}

// Returns the addresses that cannot be driven. A new one keeps its present value aside; one that
// is no longer driven takes its own back.
- (NSArray<NSNumber *> *)drive:(NSArray<NSNumber *> *)addresses {
    AUParameterTree *tree = self.audio.parameterTree;
    NSMutableArray *missing = [NSMutableArray array];
    NSMutableDictionary *own = [NSMutableDictionary dictionary];
    NSMutableData *driven = [NSMutableData data];
    for (NSNumber *address in addresses) {
        AUParameter *parameter = [tree parameterWithAddress:address.unsignedLongLongValue];
        NSNumber *value = self.own[address];
        if (parameter && automatable(parameter) && !value) value = @(parameter.value);
        if (!parameter || !automatable(parameter) || !isfinite(value.floatValue)) {
            [missing addObject:address];
            continue;
        }
        if (own[address]) continue;
        own[address] = value;
        Driven record = {parameter.address, parameter.minValue, parameter.maxValue};
        [driven appendBytes:&record length:sizeof(record)];
    }
    qsort(driven.mutableBytes, driven.length / sizeof(Driven), sizeof(Driven), compare_driven);
    NSDictionary *released = self.own;
    self.own = own;
    self.released = self.driven;
    self.releasedUntil = NSProcessInfo.processInfo.systemUptime + 0.5;
    [self replaceDriven:driven];
    [released enumerateKeysAndObjectsUsingBlock:^(NSNumber *address, NSNumber *value, BOOL *stop __unused) {
        if (!own[address]) set_value(self.audio, address, value);
    }];
    return missing;
}

- (NSDictionary *)stillValues {
    if (!self.own.count) return nil;
    NSMutableDictionary *values = [NSMutableDictionary dictionary];
    for (AUParameter *parameter in self.audio.parameterTree.allParameters) {
        NSNumber *address = @(parameter.address);
        if (readable(parameter) && !self.own[address] && isfinite(parameter.value)) values[address] = @(parameter.value);
    }
    return values;
}

- (void)keepBaseline:(NSDictionary *)state {
    self.baseline = state;
    self.stillBaseline = [self stillValues];
    self.reported = atomic_load_explicit(&_changes, memory_order_relaxed);
    self.dirty = NO;
}

- (void)detachTree {
    if (_valueObserver) [self.tree removeParameterObserver:_valueObserver];
    if (_automationObserver) [self.tree removeParameterObserver:_automationObserver];
    _valueObserver = _automationObserver = NULL;
}

- (void)attachTree {
    [self detachTree];
    self.tree = self.audio.parameterTree;
    _Atomic(uint64_t) *changes = &_changes;
    __weak FoilUnit *weak = self;
    // A driven parameter only follows its curve.
    _valueObserver = [self.tree tokenByAddingParameterObserver:^(AUParameterAddress address, AUValue value __unused) {
        if (!find_driven(weak.driven, address) && !find_driven(weak.released, address)) {
            atomic_fetch_add_explicit(changes, 1, memory_order_relaxed);
        }
    }];
    _automationObserver = [self.tree tokenByAddingParameterAutomationObserver:^(NSInteger count, const AUParameterAutomationEvent *events) {
        for (NSInteger i = 0; i < count; ++i) {
            AUParameterAutomationEvent event = events[i];
            if (event.eventType == AUParameterAutomationEventTypeValue) continue;
            dispatch_async(dispatch_get_main_queue(), ^{
                FoilUnit *unit = weak;
                if (!unit.timer) return;
                NSNumber *address = @(event.address);
                if (event.eventType == AUParameterAutomationEventTypeTouch) {
                    if (!find_driven(unit.driven, event.address)) [unit.touches addObject:address];
                }
                else if (event.eventType == AUParameterAutomationEventTypeRelease) {
                    [unit.touches removeObject:address];
                    if (!unit.touches.count) unit.snapshotError = [unit capture];
                }
            });
        }
    }];
}

- (void)beginObserving {
    if (self.timer) return;
    [self restored];
    self.touches = [NSMutableSet set];
    self.seen = atomic_load_explicit(&_changes, memory_order_relaxed);
    [self.audio addObserver:self forKeyPath:@"parameterTree" options:0 context:TreeObservation];
    [self.audio addObserver:self forKeyPath:@"allParameterValues" options:0 context:StateObservation];
    [self attachTree];
    __weak FoilUnit *weak = self;
    self.timer = [NSTimer timerWithTimeInterval:0.05 repeats:YES block:^(NSTimer *timer __unused) { [weak refresh]; }];
    [NSRunLoop.mainRunLoop addTimer:self.timer forMode:NSRunLoopCommonModes];
}

- (void)stopObserving {
    if (!self.timer) return;
    [self.timer invalidate];
    self.timer = nil;
    [self.audio removeObserver:self forKeyPath:@"parameterTree" context:TreeObservation];
    [self.audio removeObserver:self forKeyPath:@"allParameterValues" context:StateObservation];
    [self detachTree];
    self.tree = nil;
    [self.touches removeAllObjects];
}

- (void)observeValueForKeyPath:(NSString *)keyPath ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
    if (context == TreeObservation) atomic_store_explicit(&_treeChanged, true, memory_order_relaxed);
    else if (context == StateObservation) atomic_fetch_add_explicit(&_changes, 1, memory_order_relaxed);
    else [super observeValueForKeyPath:keyPath ofObject:object change:change context:context];
}

- (void)refresh {
    if (atomic_exchange_explicit(&_treeChanged, false, memory_order_relaxed)) {
        [self attachTree];
        atomic_fetch_add_explicit(&_changes, 1, memory_order_relaxed);
    }
    if (self.panel.isVisible) for (NSNumber *address in self.own) {
        AUParameter *parameter = self.sliders[address] ? [self.tree parameterWithAddress:address.unsignedLongLongValue] : nil;
        if (!parameter) continue;
        self.sliders[address].floatValue = parameter.value;
        self.labels[address].stringValue = [parameter stringFromValue:NULL] ?: @"";
    }
    uint64_t change = atomic_load_explicit(&_changes, memory_order_relaxed);
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (self.released && now >= self.releasedUntil) self.released = nil;
    if (change != self.seen) {
        self.seen = change;
        self.lastChange = now;
        self.dirty = YES;
        for (AUParameter *parameter in self.tree.allParameters) {
            if (!readable(parameter)) continue;
            NSNumber *address = @(parameter.address);
            if (self.sliders[address]) self.sliders[address].floatValue = parameter.value;
            if (self.labels[address]) self.labels[address].stringValue = [parameter stringFromValue:NULL] ?: @"";
        }
    }
    if (self.dirty && !self.touches.count && now - self.lastChange >= 0.25) self.snapshotError = [self capture];
}

- (NSDictionary *)capture {
    if (!self.timer && !self.snapshotError) return nil;
    NSDictionary *state = self.audio.fullStateForDocument;
    BOOL unreported = self.own.count && atomic_load_explicit(&_changes, memory_order_relaxed) == self.reported &&
                      [[self stillValues] isEqual:self.stillBaseline];
    if (unreported || [state isEqual:self.baseline] || (!state && !self.baseline && !self.dirty)) {
        self.dirty = NO;
        return nil;
    }
    NSData *bytes = state_bytes(state);
    NSDictionary *info = timing(self);
    if (!bytes || !info) return unit_failure(@"Could not capture Audio Unit document state or timing", self.index);
    FoilEvents *events = self.events;
    @synchronized (events) {
        if (events.items.count >= 256 || bytes.length > StateLimit - events.bytes) {
            return unit_failure(@"Audio Unit editor events are waiting for the project to apply them", self.index);
        }
        NSMutableArray *own = [NSMutableArray array];
        for (NSNumber *address in [self.own.allKeys sortedArrayUsingSelector:@selector(compare:)]) {
            [own addObject:@[address, self.own[address]]];
        }
        [events.items addObject:@{@"unit": @(self.index), @"state": bytes, @"own": own, @"timing": info}];
        events.bytes += bytes.length;
    }
    [self keepBaseline:read_state_bytes(bytes)];
    return nil;
}

- (void)restored {
    [self keepBaseline:read_state_bytes(state_bytes(self.audio.fullStateForDocument))];
    self.seen = self.reported;
    self.snapshotError = nil;
}

- (BOOL)windowShouldClose:(NSWindow *)window __unused {
    [self closeEditor];
    return NO;
}

- (void)closeEditor {
    BOOL visible = self.panel.isVisible;
    if (visible) {
        self.snapshotError = [self capture];
        if (self.snapshotError) return;
    }
    [self stopObserving];
    [self.panel orderOut:nil];
    @synchronized (self) {
        self.panelStatus = @"closed";
    }
    if (!visible) return;
    for (NSWindow *window in NSApp.windows) {
        if (window.isVisible) return;
    }
    [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
}

- (void)moveSlider:(FoilSlider *)sender {
    AUParameter *parameter = [self.tree parameterWithAddress:sender.address];
    if (!parameter || !writable(parameter)) return;
    float value = sender.floatValue;
    if (stepped(parameter)) value = parameter.minValue + roundf(value - parameter.minValue);
    parameter.value = fminf(parameter.maxValue, fmaxf(parameter.minValue, value));
    if (!find_driven(self.driven, sender.address)) atomic_fetch_add_explicit(&_changes, 1, memory_order_relaxed);
}

- (NSViewController *)genericEditor {
    self.sliders = [NSMutableDictionary dictionary];
    self.labels = [NSMutableDictionary dictionary];
    NSStackView *stack = [[NSStackView alloc] init];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.alignment = NSLayoutAttributeLeading;
    stack.spacing = 10;
    stack.edgeInsets = NSEdgeInsetsMake(16, 16, 16, 16);
    for (AUParameter *parameter in self.tree.allParameters) {
        if (!isfinite(parameter.minValue) || !isfinite(parameter.maxValue)) continue;
        NSString *name = parameter.displayName ?: @"";
        NSString *unit = parameter.unitName;
        NSString *title = unit.length ? [NSString stringWithFormat:@"%@ (%@)", name, unit] : name;
        [stack addArrangedSubview:[NSTextField labelWithString:title]];
        NSNumber *address = @(parameter.address);
        if (writable(parameter)) {
            FoilSlider *slider = [[FoilSlider alloc] initWithFrame:NSZeroRect];
            slider.minValue = parameter.minValue;
            slider.maxValue = parameter.maxValue;
            slider.floatValue = readable(parameter) ? parameter.value : parameter.minValue;
            slider.address = parameter.address;
            slider.unit = self;
            slider.target = self;
            slider.action = @selector(moveSlider:);
            slider.continuous = YES;
            slider.accessibilityLabel = title;
            [stack addArrangedSubview:slider];
            [slider.widthAnchor constraintEqualToAnchor:stack.widthAnchor constant:-32].active = YES;
            self.sliders[address] = slider;
        }
        if (readable(parameter)) {
            NSTextField *label = [NSTextField labelWithString:[parameter stringFromValue:NULL] ?: @""];
            [stack addArrangedSubview:label];
            self.labels[address] = label;
        }
    }
    if (!stack.arrangedSubviews.count) [stack addArrangedSubview:[NSTextField labelWithString:@"This Audio Unit has no exposed parameters."]];
    // A shorter document sits at the bottom of a non-flipped clip view, so size to the content.
    [stack layoutSubtreeIfNeeded];
    CGFloat height = MIN(MAX(stack.fittingSize.height, 120), 600);
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(0, 0, 400, height)];
    scroll.hasVerticalScroller = YES;
    scroll.documentView = stack;
    stack.translatesAutoresizingMaskIntoConstraints = NO;
    [NSLayoutConstraint activateConstraints:@[
        [stack.leadingAnchor constraintEqualToAnchor:scroll.contentView.leadingAnchor],
        [stack.topAnchor constraintEqualToAnchor:scroll.contentView.topAnchor],
        [stack.widthAnchor constraintEqualToAnchor:scroll.contentView.widthAnchor],
    ]];
    NSViewController *controller = [[NSViewController alloc] init];
    controller.view = scroll;
    controller.preferredContentSize = NSMakeSize(400, height);
    return controller;
}

- (void)showEditor:(NSViewController *)controller {
    [self beginObserving];
    if (!self.panel) {
        controller = controller ?: [self genericEditor];
        NSSize size = controller.preferredContentSize;
        if (size.width <= 0 || size.height <= 0) size = controller.view.fittingSize;
        if (size.width <= 0 || size.height <= 0) size = NSMakeSize(400, 380);
        self.panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, size.width, size.height)
                                               styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskResizable
                                                 backing:NSBackingStoreBuffered defer:NO];
        self.panel.title = self.name;
        self.panel.releasedWhenClosed = NO;
        self.panel.floatingPanel = YES;
        self.panel.hidesOnDeactivate = NO;
        self.panel.delegate = self;
        self.panel.contentViewController = controller;
        [self.panel center];
    } else if (self.sliders && !self.panel.isVisible) {
        // Refresh our own controls, which may have changed while hidden.
        self.panel.contentViewController = [self genericEditor];
    }
    [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
    [self.panel makeKeyAndOrderFront:nil];
    [NSApp activate];
}
@end

static BOOL format_matches(AUAudioUnitBus *bus, AVAudioFormat *format, UInt32 channels) {
    AVAudioFormat *actual = bus.format;
    return actual.channelCount == channels && actual.sampleRate == format.sampleRate &&
           actual.commonFormat == AVAudioPCMFormatFloat32 && !actual.interleaved;
}

// The main bus is stereo. The second one is enabled only if a sidechain feeds it.
static BOOL stereo_busses_match(AUAudioUnitBusArray *busses, AVAudioFormat *format, UInt32 sideChannels) {
    if (!busses.count || !format_matches(busses[0], format, 2)) return NO;
    if (sideChannels && (busses.count < 2 || !busses[1].enabled || !format_matches(busses[1], format, sideChannels))) return NO;
    for (NSUInteger i = sideChannels ? 2 : 1; i < busses.count; ++i) if (busses[i].enabled) return NO;
    return YES;
}

static NSString *instrument_bus_problem(AUAudioUnitBusArray *inputs, AUAudioUnitBusArray *outputs) {
    if (inputs.count) return @"Audio Unit instruments must have no input buses";
    if (outputs.count != 1) return @"Audio Unit instruments must have exactly one output bus";
    return nil;
}

static BOOL render_format_matches(FoilUnit *unit) {
    AUAudioUnit *audio = unit.audio;
    if (!audio.renderResourcesAllocated || audio.maximumFramesToRender < unit.maxFrames) return NO;
    AUAudioUnitBusArray *inputs = audio.inputBusses, *outputs = audio.outputBusses;
    if (unit.instrument) {
        return !instrument_bus_problem(inputs, outputs) && outputs[0].enabled && format_matches(outputs[0], unit.format, 2);
    }
    return stereo_busses_match(inputs, unit.format, unit.sideChannels) && stereo_busses_match(outputs, unit.format, 0);
}

static NSDictionary *configure_busses(FoilUnit *unit, AUAudioUnitBusArray *busses, AVAudioFormat *format) {
    for (NSUInteger i = 1; i < busses.count; ++i) {
        busses[i].enabled = NO;
        if (busses[i].enabled) return unit_failure(@"The Audio Unit requires an additional bus", unit.index);
    }
    AUAudioUnitBus *bus = busses[0];
    bus.enabled = YES;
    NSError *error = nil;
    if (![bus setFormat:format error:&error] || !format_matches(bus, format, 2)) {
        return plugin_error(error, @"Audio Unit does not support stereo float32 at the selected sample rate", unit.index);
    }
    return nil;
}

// A unit that refuses the side bus has no sidechain input. Its main busses still work.
static void configure_sidechain(FoilUnit *unit, AUAudioUnitBusArray *inputs, AVAudioFormat *format) {
    if (inputs.count < 2) return;
    AUAudioUnitBus *bus = inputs[1];
    AVAudioChannelCount channels = bus.format.channelCount;
    if (channels != 1 && channels != 2) return;
    unit.hasSidechain = YES;
    if (!unit.keyed) return;
    AVAudioFormat *side = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:format.sampleRate channels:channels];
    NSError *error = nil;
    if (side && [bus setFormat:side error:&error] && format_matches(bus, format, channels)) {
        bus.enabled = YES;
        if (bus.enabled) {
            unit.sideChannels = channels;
            return;
        }
    }
    unit.hasSidechain = NO;
}

static NSDictionary *configure(FoilUnit *unit, AVAudioFormat *format, uint32_t maxFrames,
                               BOOL offline, NSDictionary *spec, RenderContext *context) {
    AUAudioUnit *audio = unit.audio;
    NSString *encoded = spec[@"state"];
    unit.factoryState = read_state_bytes(state_bytes(audio.fullStateForDocument));
    if (encoded.length) {
        NSDictionary *state = state_dictionary(encoded);
        if (!state) return unit_failure(@"Invalid binary Audio Unit document state", unit.index);
        audio.fullStateForDocument = state;
    }
    for (NSArray *pair in spec[@"own"]) set_value(audio, pair[0], pair[1]);
    unit.keyed = [spec[@"sidechain"] boolValue];
    AUAudioUnitBusArray *inputs = audio.inputBusses, *outputs = audio.outputBusses;
    if (unit.instrument) {
        NSString *problem = instrument_bus_problem(inputs, outputs);
        if (problem) return unit_failure(problem, unit.index);
    } else {
        if (!inputs.count || !outputs.count) return unit_failure(@"The Audio Unit must have stereo input and output", unit.index);
        NSDictionary *error = configure_busses(unit, inputs, format);
        if (error) return error;
        configure_sidechain(unit, inputs, format);
    }
    NSDictionary *busError = configure_busses(unit, outputs, format);
    if (busError) return busError;
    audio.maximumFramesToRender = maxFrames;
    audio.renderingOffline = offline;
    install_context(audio, context);
    unit.scheduleParameter = audio.scheduleParameterBlock;
    NSError *error = nil;
    if (![audio allocateRenderResourcesAndReturnError:&error]) {
        return plugin_error(error, @"Could not allocate stereo Audio Unit render resources", unit.index);
    }
    unit.format = format;
    unit.maxFrames = maxFrames;
    if (!render_format_matches(unit)) {
        NSString *problem = unit.instrument ? instrument_bus_problem(audio.inputBusses, audio.outputBusses) : nil;
        return unit_failure(problem ?: @"The Audio Unit changed the negotiated render format", unit.index);
    }
    unit.render = audio.renderBlock;
    if (!unit.render || !timing(unit)) return unit_failure(@"Audio Unit returned an invalid render block, latency, or tail time", unit.index);
    if (unit.instrument) {
        unit.scheduleMIDI = audio.scheduleMIDIEventBlock;
        if (!unit.scheduleMIDI) return unit_failure(@"Audio Unit instrument does not support MIDI event scheduling", unit.index);
    }
    return nil;
}

// This waits on the IPC worker, never with the AppKit event loop blocked.
static FoilUnit *instantiate(id spec, NSUInteger index, FoilEvents *events, NSDictionary **error) {
    AudioComponentDescription description;
    uint64_t version;
    if (![spec isKindOfClass:NSDictionary.class] || !read_description(spec[@"description"], &description) ||
        !uint_value(spec[@"version"], &version) || version > UINT32_MAX || ![spec[@"state"] isKindOfClass:NSString.class] ||
        !is_value_list(spec[@"own"]) || !is_address_list(spec[@"driven"]) || !is_bool(spec[@"sidechain"])) {
        *error = unit_failure(@"Invalid Audio Unit description, version, or state", index);
        return nil;
    }
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block NSError *instantiateError;
    __block NSDictionary *validationError;
    __block AUAudioUnit *audio;
    __block NSString *name;
    dispatch_async(dispatch_get_main_queue(), ^{
        NSArray *matches = [AVAudioUnitComponentManager.sharedAudioUnitComponentManager componentsMatchingDescription:description];
        AVAudioUnitComponent *exact = nil;
        for (AVAudioUnitComponent *component in matches) {
            if (!same_description(component.audioComponentDescription, description)) continue;
            exact = component;
            if (component.version == version) break;
        }
        if (!exact || exact.version != version) {
            validationError = exact ? failure(@"version", [NSString stringWithFormat:@"%@ (%@): saved %llu, installed %lu",
                                                             exact.name, describe(description), version, exact.version], @(index))
                                    : failure(@"missing", describe(description), @(index));
            dispatch_semaphore_signal(ready);
            return;
        }
        name = exact.name ?: describe(description);
        [AUAudioUnit instantiateWithComponentDescription:description options:0 completionHandler:^(AUAudioUnit *instance, NSError *cause) {
            audio = instance;
            instantiateError = cause;
            dispatch_semaphore_signal(ready);
        }];
    });
    dispatch_semaphore_wait(ready, DISPATCH_TIME_FOREVER);
    if (validationError || !audio) {
        *error = validationError ?: plugin_error(instantiateError, @"Could not instantiate the Audio Unit", index);
        return nil;
    }
    __block BOOL exact;
    dispatch_sync(dispatch_get_main_queue(), ^{
        exact = same_description(audio.componentDescription, description) && audio.componentVersion == version;
    });
    if (!exact) {
        *error = failure(@"version", [NSString stringWithFormat:@"%@ did not instantiate the saved component version", name], @(index));
        return nil;
    }
    FoilUnit *unit = [[FoilUnit alloc] init];
    unit.audio = audio;
    unit.instrument = description.componentType == kAudioUnitType_MusicDevice;
    unit.index = index;
    unit.events = events;
    unit.name = name;
    return unit;
}

static AURenderPullInputBlock make_pull(RenderContext *context) {
    return ^AUAudioUnitStatus(AudioUnitRenderActionFlags *flags __unused, const AudioTimeStamp *stamp,
                              AUAudioFrameCount frames, NSInteger bus, AudioBufferList *buffers) {
        float *const *planes = context->input;
        UInt32 channels = 2;
        if (bus == 1 && context->sideChannels) {
            planes = context->side;
            channels = context->sideChannels;
        } else if (bus != 0) return kAudioUnitErr_NoConnection;
        double offset = (stamp && (stamp->mFlags & kAudioTimeStampSampleTimeValid)) ? stamp->mSampleTime - context->position : 0;
        if (!buffers || buffers->mNumberBuffers != channels || !isfinite(offset) || offset < 0 ||
            offset > context->frames || floor(offset) != offset || frames > context->frames - (uint32_t)offset) {
            return kAudioUnitErr_InvalidPropertyValue;
        }
        for (NSUInteger channel = 0; channel < channels; ++channel) {
            AudioBuffer *buffer = &buffers->mBuffers[channel];
            size_t length = frames * sizeof(float);
            if (buffer->mNumberChannels != 1 || (buffer->mData && buffer->mDataByteSize < length)) return kAudioUnitErr_FormatNotSupported;
            float *input = planes[channel] + (size_t)offset;
            if (buffer->mData && buffer->mData != input) memmove(buffer->mData, input, length);
            else buffer->mData = input;
            buffer->mDataByteSize = (UInt32)length;
        }
        return noErr;
    };
}

typedef struct { UInt32 mNumberBuffers; AudioBuffer mBuffers[2]; } StereoBuffers;

static BOOL read_midi_count(const uint8_t *bytes, uint32_t length, uint32_t frames, uint32_t *count) {
    if (length < MIDIHeader) return NO;
    uint32_t size = OSReadLittleInt32(bytes, PCMHeader);
    if (size > MIDIEventLimit || length != MIDIHeader + MIDIEventSize * size) return NO;
    uint32_t previous = 0;
    const uint8_t *event = bytes + MIDIHeader;
    for (uint32_t i = 0; i < size; ++i, event += MIDIEventSize) {
        uint32_t offset = OSReadLittleInt32(event, 0);
        uint8_t status = event[4] & 0xf0;
        if (offset < previous || offset >= frames || (status != 0x80 && status != 0x90 && status != 0xb0) ||
            event[5] >= 128 || event[6] >= 128) return NO;
        previous = offset;
    }
    *count = size;
    return YES;
}

// Checks the values for the block that follows them. Offsets do not decrease.
static BOOL read_parameters(const uint8_t *bytes, uint32_t length, NSUInteger units, uint32_t *count) {
    if (length < ParameterHeader) return NO;
    uint32_t size = OSReadLittleInt32(bytes, PCMHeader), frames = OSReadLittleInt32(bytes, 24), previous = 0;
    if (!size || size > ParameterLimit * units || length != ParameterHeader + ParameterSize * size) return NO;
    const uint8_t *value = bytes + ParameterHeader;
    for (uint32_t i = 0; i < size; ++i, value += ParameterSize) {
        uint32_t offset = OSReadLittleInt32(value, 4);
        uint64_t bits = OSReadLittleInt64(value, 16);
        double plain;
        memcpy(&plain, &bits, sizeof(plain));
        if (OSReadLittleInt32(value, 0) >= units || offset < previous || offset >= frames || !isfinite(plain)) return NO;
        previous = offset;
    }
    *count = size;
    return YES;
}

static BOOL claim_instrument(FoilUnit *unit, InstrumentUsage usage) {
    @synchronized (unit) {
        if (unit.instrumentUsage == InstrumentUnused) unit.instrumentUsage = usage;
        return unit.instrumentUsage == usage;
    }
}

// Splits interleaved stereo into its planes, unless a sample is not finite.
static BOOL read_stereo(const uint8_t *pcm, uint32_t frames, float *const *planes) {
    for (uint32_t frame = 0; frame < frames; ++frame) {
        for (unsigned channel = 0; channel < 2; ++channel) {
            uint32_t bits = OSReadLittleInt32(pcm, (frame * 2 + channel) * 4);
            float sample;
            memcpy(&sample, &bits, sizeof(sample));
            if (!isfinite(sample)) return NO;
            planes[channel][frame] = sample;
        }
    }
    return YES;
}

static NSDictionary *render_pcm(NSArray<FoilUnit *> *units, AURenderPullInputBlock pull, RenderContext *context,
                                uint8_t *bytes, uint32_t frames, uint64_t firstFrame, uint32_t midiCount) {
    context->position = (double)firstFrame;
    context->frames = frames;
    uint8_t *pcm = bytes + PCMHeader;
    FoilUnit *first = units.firstObject;
    if (pull && (!read_stereo(pcm, frames, context->planes[0]) ||
                 (first.keyed && !read_stereo(pcm + 8 * frames, frames, context->side)))) {
        return failure(@"request", @"Non-finite input PCM", nil);
    }
    if (first.sideChannels == 1) {
        for (uint32_t frame = 0; frame < frames; ++frame) {
            context->side[0][frame] = (context->side[0][frame] + context->side[1][frame]) * 0.5f;
        }
    }
    AudioTimeStamp stamp = {.mSampleTime = context->position, .mFlags = kAudioTimeStampSampleTimeValid};
    unsigned input = 0;
    uint32_t length = frames * sizeof(float);
    for (FoilUnit *unit in units) {
        unsigned output = pull ? 1 - input : 0;
        if (pull) {
            context->input[0] = context->planes[input][0];
            context->input[1] = context->planes[input][1];
        } else {
            memset(context->planes[output][0], 0, length);
            memset(context->planes[output][1], 0, length);
            AUScheduleMIDIEventBlock schedule = unit.scheduleMIDI;
            const uint8_t *event = bytes + MIDIHeader;
            for (uint32_t i = 0; i < midiCount; ++i, event += MIDIEventSize) {
                schedule((AUEventSampleTime)(firstFrame + OSReadLittleInt32(event, 0)), 0, 3, event + 4);
            }
        }
        StereoBuffers buffers = {2, {{1, length, context->planes[output][0]}, {1, length, context->planes[output][1]}}};
        AudioUnitRenderActionFlags flags = 0;
        context->sideChannels = unit.sideChannels;
        [unit lockRender];
        [unit schedule:context];
        AUAudioUnitStatus status = unit.render(&flags, &stamp, frames, 0, (AudioBufferList *)&buffers, pull);
        [unit unlockRender];
        if (status != noErr) {
            return failure(authorization_status(status) ? @"authorization" : @"unit",
                           [NSString stringWithFormat:@"%@: Audio Unit render status %d at frame %llu", unit.name, status, firstFrame], @(unit.index));
        }
        if (buffers.mNumberBuffers != 2) return unit_failure(@"Audio Unit changed the number of output buffers", unit.index);
        for (unsigned channel = 0; channel < 2; ++channel) {
            AudioBuffer buffer = buffers.mBuffers[channel];
            float *samples = context->planes[output][channel];
            if (buffer.mNumberChannels != 1 || buffer.mDataByteSize < length || !buffer.mData) {
                return unit_failure(@"Audio Unit changed the stereo output format", unit.index);
            }
            if (flags & kAudioUnitRenderAction_OutputIsSilence) {
                memset(samples, 0, length);
                continue;
            }
            if (buffer.mData != samples) memmove(samples, buffer.mData, length);
            for (uint32_t frame = 0; frame < frames; ++frame) {
                if (!isfinite(samples[frame])) return unit_failure(@"Audio Unit produced non-finite samples", unit.index);
            }
        }
        input = output;
    }
    context->discontinuity = NO;
    context->transport.changed = NO;
    for (uint32_t frame = 0; frame < frames; ++frame) {
        for (unsigned channel = 0; channel < 2; ++channel) {
            uint32_t bits;
            memcpy(&bits, &context->planes[input][channel][frame], sizeof(bits));
            OSWriteLittleInt32(pcm, (frame * 2 + channel) * 4, bits);
        }
    }
    return nil;
}

static NSDictionary *flush(NSArray<FoilUnit *> *units) {
    for (FoilUnit *unit in units) {
        unit.snapshotError = [unit capture];
        if (unit.snapshotError) return unit.snapshotError;
    }
    return nil;
}

static id factory_presets(FoilUnit *unit, NSNumber *selection, NSDictionary **error) {
    NSArray<AUAudioUnitPreset *> *presets = unit.audio.factoryPresets;
    NSMutableArray *items = selection ? nil : [NSMutableArray arrayWithCapacity:presets.count];
    NSMutableSet *numbers = presets.count ? [NSMutableSet setWithCapacity:presets.count] : nil;
    AUAudioUnitPreset *selected = nil;
    for (AUAudioUnitPreset *preset in presets) {
        NSNumber *number = @(preset.number);
        if (preset.number < 0 || [numbers containsObject:number]) {
            *error = unit_failure(@"Audio Unit returned a negative or duplicate factory preset number", unit.index);
            return nil;
        }
        [numbers addObject:number];
        if (!selection) [items addObject:@{@"number": number, @"name": preset.name ?: @""}];
        else if ([number isEqualToNumber:selection]) selected = preset;
    }
    if (!selection) return items;
    if (!selected) {
        *error = unit_failure(@"Audio Unit factory preset was not found", unit.index);
        return nil;
    }
    unit.audio.currentPreset = selected;
    AUAudioUnitPreset *current = unit.audio.currentPreset;
    if (!current || current.number != selection.longLongValue) {
        *error = unit_failure(@"Audio Unit did not select the requested factory preset", unit.index);
        return nil;
    }
    if (!render_format_matches(unit) || !timing(unit)) {
        *error = unit_failure(@"Factory preset changed the negotiated Audio Unit render format or timing", unit.index);
        return nil;
    }
    NSDictionary *state = unit.audio.fullStateForDocument;
    NSData *bytes = [state isKindOfClass:NSDictionary.class] ? state_bytes(state) : nil;
    if (!bytes.length || bytes.length > PresetStateLimit) {
        *error = unit_failure(@"Factory preset has no restorable Audio Unit document state within the 32 MiB limit", unit.index);
        return nil;
    }
    return [bytes base64EncodedStringWithOptions:0];
}

static id edit_unit(NSString *op, NSDictionary *args, FoilUnit *unit, NSDictionary **error) {
    if ([op isEqualToString:@"factory_presets"]) return factory_presets(unit, nil, error);
    if ([op isEqualToString:@"select_factory_preset"]) {
        uint64_t number;
        if (!uint_value(args[@"number"], &number) || number > INT64_MAX) {
            *error = unit_failure(@"Invalid Audio Unit factory preset number", unit.index);
            return nil;
        }
        return factory_presets(unit, @(number), error);
    }
    if ([op isEqualToString:@"parameter"]) {
        if (!args[@"address"]) return parameters(unit.audio);
        uint64_t address;
        double value;
        if (!uint_value(args[@"address"], &address) || !float_value(args[@"value"], &value)) {
            *error = unit_failure(@"Invalid Audio Unit parameter address or value", unit.index);
            return nil;
        }
        AUParameter *parameter = [unit.audio.parameterTree parameterWithAddress:address];
        if (!parameter || !writable(parameter) || value < parameter.minValue || value > parameter.maxValue ||
            (stepped(parameter) && floor(value - parameter.minValue) != value - parameter.minValue)) {
            *error = unit_failure(@"Audio Unit parameter is read-only or out of range", unit.index);
            return nil;
        }
        if ((*error = [unit capture])) return nil;
        parameter.value = (float)value;
        [unit restored];
        if (!isfinite(parameter.value)) *error = unit_failure(@"Audio Unit parameter returned a non-finite value", unit.index);
        return *error ? nil : @(parameter.value);
    }
    if ([op isEqualToString:@"state"]) {
        id encoded = args[@"state"];
        if (!encoded) {
            NSDictionary *state = unit.audio.fullStateForDocument;
            if (!state) return @"";
            NSData *bytes = state_bytes(state);
            if (!bytes) *error = unit_failure(@"Could not serialize Audio Unit document state", unit.index);
            return [bytes base64EncodedStringWithOptions:0];
        }
        NSDictionary *state = [encoded isKindOfClass:NSString.class] && ![encoded length] ? unit.factoryState : state_dictionary(encoded);
        id values = args[@"own"] ?: @[];
        if (!state || !is_value_list(values)) {
            *error = unit_failure(@"Invalid or unavailable Audio Unit document state", unit.index);
            return nil;
        }
        if ((*error = [unit capture])) return nil;
        FoilEvents *events = unit.events;
        @synchronized (events) {
            for (NSDictionary *edit in events.items) {
                if ([edit[@"unit"] unsignedIntegerValue] == unit.index) {
                    *error = unit_failure(@"Apply pending Audio Unit edits before restoring state", unit.index);
                    return nil;
                }
            }
        }
        NSDictionary *prior = read_state_bytes(state_bytes(unit.audio.fullStateForDocument)), *priorOwn = unit.own;
        NSArray<NSNumber *> *driven = unit.own.allKeys;
        [unit replaceDriven:nil];
        unit.audio.fullStateForDocument = state;
        NSDictionary *info = timing(unit);
        if (!info || !render_format_matches(unit)) {
            unit.audio.fullStateForDocument = prior;
            unit.own = [priorOwn mutableCopy];
            [unit drive:driven];
            [unit restored];
            *error = unit_failure(@"Audio Unit state changed the negotiated render format or timing", unit.index);
            return nil;
        }
        unit.own = [NSMutableDictionary dictionary];
        for (NSArray *pair in values) {
            if (priorOwn[pair[0]]) unit.own[pair[0]] = pair[1];
            else set_value(unit.audio, pair[0], pair[1]);
        }
        [unit drive:driven];
        if (unit.timer) [unit restored];
        return info;
    }
    if ([op isEqualToString:@"automation"]) {
        if (!is_address_list(args[@"addresses"])) {
            *error = unit_failure(@"Invalid Audio Unit parameter addresses", unit.index);
            return nil;
        }
        if ((*error = [unit capture])) return nil;
        NSArray *missing = [unit drive:args[@"addresses"]];
        if (unit.timer) [unit restored];
        return missing;
    }
    return nil;
}

static void open_editor(FoilUnit *unit) {
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 10;
    uint64_t ticket;
    @synchronized (unit) {
        if ([unit.panelStatus isEqualToString:@"pending"]) return;
        ticket = ++unit.panelTicket;
        unit.panelStatus = @"pending";
        unit.panelError = nil;
        unit.panelDeadline = deadline;
    }
    __weak FoilUnit *weak = unit;
    void (^finish)(NSViewController *) = ^(NSViewController *controller) {
        FoilUnit *unit = weak;
        if (!unit) return;
        @synchronized (unit) {
            if (unit.panelTicket != ticket) return;
        }
        if (NSProcessInfo.processInfo.systemUptime >= deadline) {
            BOOL visible = unit.panel.isVisible;
            @synchronized (unit) {
                unit.panelStatus = visible ? @"open" : @"closed";
                unit.panelError = failure(@"timeout", @"Audio Unit editor did not open in time", @(unit.index));
            }
            return;
        }
        [unit showEditor:controller];
        BOOL shown = unit.panel.isVisible;
        @synchronized (unit) {
            if (unit.panelTicket != ticket) shown = NO;
            else {
                unit.panelStatus = shown ? @"open" : @"closed";
                if (!shown) unit.panelError = unit_failure(@"Audio Unit editor window could not be shown", unit.index);
            }
        }
        if (!shown) [unit closeEditor];
    };
    dispatch_async(dispatch_get_main_queue(), ^{
        @synchronized (unit) {
            if (unit.panelTicket != ticket) return;
        }
        if (unit.panel || NSProcessInfo.processInfo.systemUptime >= deadline) finish(nil);
        else [unit.audio requestViewControllerWithCompletionHandler:^(NSViewController *controller) {
            dispatch_async(dispatch_get_main_queue(), ^{ finish(controller); });
        }];
    });
}

static void close_editor(FoilUnit *unit) {
    BOOL visible = unit.panel.isVisible;
    @synchronized (unit) {
        ++unit.panelTicket;
        unit.panelStatus = visible ? @"open" : @"closed";
        unit.panelError = nil;
    }
    [unit closeEditor];
}

static void serve_editor(int fd, NSArray<FoilUnit *> *units, FoilEvents *events) {
    uint64_t previousRequest = 0;
    for (;;) @autoreleasepool {
        uint8_t kind;
        uint32_t length;
        if (!receive_header(fd, &kind, &length) || kind != Control) break;
        NSDictionary *request = read_control(fd, length);
        NSString *op = request[@"op"];
        uint64_t requestID;
        if (![op isKindOfClass:NSString.class] || !uint_value(request[@"request_id"], &requestID) || requestID <= previousRequest) break;
        previousRequest = requestID;
        NSDictionary *args = [request[@"args"] isKindOfClass:NSDictionary.class] ? request[@"args"] : nil;
        NSString *action = [args[@"action"] isKindOfClass:NSString.class] ? args[@"action"] : nil;
        __block NSDictionary *error = nil;
        __block id result = nil;
        uint64_t index;
        if ([op isEqualToString:@"editor"] && [action isEqualToString:@"next"]) {
            NSDictionary *event;
            @synchronized (events) {
                event = events.items.firstObject;
                if (event) {
                    events.bytes -= [event[@"state"] length];
                    [events.items removeObjectAtIndex:0];
                }
            }
            if (event) {
                result = @{@"unit": event[@"unit"], @"state": [event[@"state"] base64EncodedStringWithOptions:0],
                           @"own": event[@"own"], @"timing": event[@"timing"]};
            } else {
                for (FoilUnit *unit in units) if ((error = unit.snapshotError)) break;
            }
        } else if ([op isEqualToString:@"editor"] && ([action isEqualToString:@"flush"] || [action isEqualToString:@"finish"])) {
            dispatch_sync(dispatch_get_main_queue(), ^{
                error = flush(units);
                if (error || ![action isEqualToString:@"finish"]) return;
                for (FoilUnit *unit in units) {
                    close_editor(unit);
                    if ((error = unit.snapshotError)) return;
                }
                @synchronized (events) {
                    if (events.items.count) error = failure(@"request", @"Apply pending Audio Unit edits before closing", nil);
                }
            });
        } else if (uint_value(args[@"unit"], &index) && index < units.count) {
            FoilUnit *unit = units[(NSUInteger)index];
            if ([op isEqualToString:@"editor"]) {
                if ([action isEqualToString:@"open"]) open_editor(unit);
                else if ([action isEqualToString:@"close"]) {
                    dispatch_sync(dispatch_get_main_queue(), ^{
                        close_editor(unit);
                        error = unit.snapshotError;
                    });
                } else if ([action isEqualToString:@"status"]) {
                    @synchronized (unit) {
                        if ([unit.panelStatus isEqualToString:@"pending"] &&
                            NSProcessInfo.processInfo.systemUptime >= unit.panelDeadline) {
                            ++unit.panelTicket;
                            unit.panelStatus = @"closed";
                            unit.panelError = failure(@"timeout", @"Audio Unit editor did not open in time", @(unit.index));
                        }
                        result = unit.panelStatus ?: @"closed";
                        error = unit.panelError;
                    }
                } else error = failure(@"request", @"Unknown Audio Unit editor operation", nil);
            } else if ([op isEqualToString:@"factory_presets"] || [op isEqualToString:@"select_factory_preset"]) {
                if (units.count != 1 || !unit.instrument || !claim_instrument(unit, InstrumentPresets)) {
                    error = unit_failure(@"Factory presets require a single Audio Unit instrument that has not started rendering", unit.index);
                } else dispatch_sync(dispatch_get_main_queue(), ^{ result = edit_unit(op, args, unit, &error); });
            } else if ([op isEqualToString:@"parameter"] || [op isEqualToString:@"state"] || [op isEqualToString:@"automation"]) {
                dispatch_sync(dispatch_get_main_queue(), ^{ result = edit_unit(op, args, unit, &error); });
            } else error = failure(@"request", @"Unexpected Audio Unit editor operation", nil);
        } else error = failure(@"request", @"Unknown Audio Unit slot", nil);
        if (!send_control(fd, op, @(requestID), result, error)) break;
    }
    shutdown(fd, SHUT_RDWR);
}

static void release_units(NSMutableArray<FoilUnit *> *units) {
    dispatch_sync(dispatch_get_main_queue(), ^{
        for (FoilUnit *unit in units) {
            close_editor(unit);
            [unit stopObserving];
            unit.panel.delegate = nil;
            [unit.panel close];
            unit.panel = nil;
            [unit.audio deallocateRenderResources];
            unit.audio.musicalContextBlock = nil;
            unit.audio.transportStateBlock = nil;
        }
        [units removeAllObjects];
    });
}

static void serve(int fd, int editor) {
    NSMutableArray<FoilUnit *> *units = [NSMutableArray array];
    dispatch_group_t controls = dispatch_group_create();
    FoilEvents *events = [[FoilEvents alloc] init];
    RenderContext context = {0};
    AURenderPullInputBlock pull = make_pull(&context);
    uint32_t capacity = 0, bufferLength = 0;
    uint8_t *pcm = NULL, *values = NULL;
    float *planar = NULL;
    BOOL prepared = NO, generationKnown = NO, sequenceKnown = NO, configured = NO;
    BOOL instrument = NO, instrumentStarted = NO, keyed = NO;
    uint64_t generation = 0, sequence = 0, previousRequest = 1;
    BOOL done = NO;
    while (!done) @autoreleasepool {
        uint8_t kind;
        uint32_t length;
        if (!receive_header(fd, &kind, &length)) break;
        context.valueCount = 0;
        if (kind == InputParameters) {
            if (!prepared || length > ParameterHeader + ParameterSize * ParameterLimit * units.count || !transfer(fd, values, length, NO) ||
                !read_parameters(values, length, units.count, &context.valueCount) ||
                !receive_header(fd, &kind, &length) || (kind != InputPCM && kind != InputMIDI)) break;
        }
        if (kind == InputPCM || kind == InputMIDI) {
            if (!prepared || length < PCMHeader || length > bufferLength || !transfer(fd, pcm, length, NO)) break;
            if (context.valueCount && memcmp(pcm, values, PCMHeader)) break;
            uint64_t nextGeneration = OSReadLittleInt64(pcm, 0), nextSequence = OSReadLittleInt64(pcm, 8);
            uint64_t firstFrame = OSReadLittleInt64(pcm, 16);
            uint32_t frames = OSReadLittleInt32(pcm, 24);
            if (!frames || frames > capacity || firstFrame > ExactFrameLimit - frames ||
                (generationKnown && generation != nextGeneration) || (sequenceKnown && sequence >= nextSequence)) break;
            uint32_t outputLength = PCMHeader + 8 * frames, midiCount = 0;
            NSDictionary *error = nil;
            if (instrument != (kind == InputMIDI)) {
                error = failure(@"request", @"Render input does not match the Audio Unit chain type", nil);
            } else if (instrument && !read_midi_count(pcm, length, frames, &midiCount)) {
                error = failure(@"request", @"Invalid Audio Unit MIDI event block", nil);
            } else if (!instrument && length != PCMHeader + (keyed ? 16 : 8) * frames) {
                error = failure(@"request", @"Invalid Audio Unit PCM block size", nil);
            } else if (instrument && !instrumentStarted && !claim_instrument(units[0], InstrumentRendering)) {
                error = unit_failure(@"A factory preset worker cannot render Audio Unit instruments", 0);
            } else {
                instrumentStarted = instrument;
                generation = nextGeneration;
                sequence = nextSequence;
                generationKnown = sequenceKnown = YES;
                error = render_pcm(units, instrument ? (AURenderPullInputBlock)nil : pull, &context, pcm, frames, firstFrame, midiCount);
            }
            if (!(error ? send_control(fd, @"pcm", @0, nil, error) : send_frame(fd, OutputPCM, pcm, outputLength))) break;
            continue;
        }
        if (kind != Control) break;
        NSDictionary *request = read_control(fd, length);
        NSString *op = request[@"op"];
        uint64_t requestID;
        if (![op isKindOfClass:NSString.class] || !uint_value(request[@"request_id"], &requestID) || requestID <= previousRequest) break;
        previousRequest = requestID;
        id args = request[@"args"];
        __block NSDictionary *error = nil;
        __block id result = nil;
        if (([op isEqualToString:@"enumerate"] || [op isEqualToString:@"enumerate_instruments"]) && !configured) {
            configured = YES;
            BOOL listInstruments = [op isEqualToString:@"enumerate_instruments"];
            dispatch_sync(dispatch_get_main_queue(), ^{ result = enumerate(listInstruments); });
        } else if (([op isEqualToString:@"prepare"] || [op isEqualToString:@"probe"]) && !configured) {
            configured = YES;
            BOOL probe = [op isEqualToString:@"probe"];
            id config = [args isKindOfClass:NSDictionary.class] ? args[@"config"] : nil;
            id specs = [args isKindOfClass:NSDictionary.class] ? args[@"units"] : nil;
            uint64_t rate, maxFrames;
            if (![config isKindOfClass:NSDictionary.class] || ![specs isKindOfClass:NSArray.class] ||
                (probe && [specs count] != 1) ||
                !uint_value(config[@"rate_hz"], &rate) || !rate || rate > UINT32_MAX ||
                !uint_value(config[@"max_frames"], &maxFrames) || !maxFrames || maxFrames > FrameLimit || !is_bool(config[@"offline"])) {
                error = failure(@"request", @"Invalid Audio Unit render configuration", nil);
            } else {
                NSUInteger index = 0;
                for (id spec in specs) {
                    AudioComponentDescription description;
                    if ([spec isKindOfClass:NSDictionary.class] && read_description(spec[@"description"], &description) &&
                        description.componentType == kAudioUnitType_MusicDevice) {
                        instrument = YES;
                        if ([specs count] != 1) error = unit_failure(@"An Audio Unit instrument must be the only unit in its chain", index);
                        break;
                    }
                    ++index;
                }
                NSUInteger position = 0;
                for (id spec in specs) {
                    if ([spec isKindOfClass:NSDictionary.class] && is_bool(spec[@"sidechain"]) && [spec[@"sidechain"] boolValue]) {
                        // Only the first unit of an effect chain can take a sidechain.
                        if (position || instrument) error = failure(@"request", @"Invalid Audio Unit render configuration", nil);
                        keyed = YES;
                    }
                    ++position;
                }
                capacity = (uint32_t)maxFrames;
                if (!probe && !error) {
                    unsigned planes = instrument ? 2 : 4, sidePlanes = keyed ? 2 : 0;
                    bufferLength = PCMHeader + (keyed ? 16 : 8) * capacity;
                    if (instrument) bufferLength = MAX(bufferLength, MIDIHeader + MIDIEventSize * MIDIEventLimit);
                    pcm = malloc(bufferLength);
                    planar = calloc((planes + sidePlanes) * capacity, sizeof(float));
                    values = malloc(ParameterHeader + ParameterSize * ParameterLimit * [specs count]);
                    context.values = values;
                    if (!pcm || !planar || !values) error = failure(@"request", @"Could not allocate Audio Unit render buffers", nil);
                    else {
                        for (unsigned i = 0; i < planes; ++i) context.planes[i / 2][i % 2] = planar + i * capacity;
                        for (unsigned i = 0; i < sidePlanes; ++i) context.side[i] = planar + (planes + i) * capacity;
                    }
                }
                context.rate = (double)rate;
                context.discontinuity = YES;
                RenderContext *renderContext = &context;
                AVAudioFormat *format = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:(double)rate channels:2];
                if (!format) error = failure(@"request", @"Invalid stereo Audio Unit format", nil);
                NSMutableArray *infos = [NSMutableArray array];
                for (id spec in specs) {
                    if (error) break;
                    NSDictionary *validation;
                    FoilUnit *unit = instantiate(spec, units.count, events, &validation);
                    if (!unit) { error = validation; break; }
                    [units addObject:unit];
                    dispatch_sync(dispatch_get_main_queue(), ^{
                        error = configure(unit, format, (uint32_t)maxFrames, [config[@"offline"] boolValue], spec, renderContext);
                        if (error) return;
                        NSMutableDictionary *info = [timing(unit) mutableCopy];
                        info[@"missing"] = [unit drive:spec[@"driven"]];
                        [infos addObject:info];
                    });
                }
                if (!error) {
                    prepared = !probe;
                    result = probe ? infos.firstObject : infos;
                }
                if (prepared) {
                    dispatch_group_async(controls, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                        @autoreleasepool { serve_editor(editor, units, events); }
                    });
                } else release_units(units);
            }
        } else if ([op isEqualToString:@"close"]) {
            done = YES;
        } else if (prepared && [op isEqualToString:@"reset"] && [args isKindOfClass:NSDictionary.class] && uint_value(args[@"generation"], &generation)) {
            for (FoilUnit *unit in units) [unit.audio reset];
            generationKnown = YES;
            sequenceKnown = NO;
            context.discontinuity = YES;
        } else if (prepared && [op isEqualToString:@"transport"] && read_transport(args, &context.transport)) {
        } else error = failure(@"request", @"Unexpected Audio Unit host operation", nil);
        if (!send_control(fd, op, @(requestID), result, error)) break;
    }
    shutdown(editor, SHUT_RDWR);
    dispatch_group_wait(controls, DISPATCH_TIME_FOREVER);
    close(editor);
    release_units(units);
    free(pcm);
    free(values);
    free(planar);
}

int foil_au_run(void) {
    @autoreleasepool {
        int fd = STDIN_FILENO;
        if (!connected_socket(fd)) return 1;
        // A direct invocation on a socket that never speaks the protocol must not start AppKit.
        struct timeval deadline = {.tv_sec = 10};
        if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof(deadline))) return 2;
        uint8_t kind;
        uint32_t length;
        if (!receive_header(fd, &kind, &length) || kind != Control || length > 1024) return 2;
        NSDictionary *hello = read_control(fd, length);
        uint64_t idValue, version;
        if (![hello[@"op"] isEqual:@"hello"] || !uint_value(hello[@"request_id"], &idValue) || idValue != 1 ||
            !uint_value(hello[@"args"], &version) || version != ProtocolVersion) return 2;
        deadline.tv_sec = 0;
        if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof(deadline))) return 2;
        if (!connected_socket(STDOUT_FILENO)) return 2;
        // Move the inherited editor socket off stdout before any plug-in can write there.
        int editor = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, STDERR_FILENO + 1);
        if (editor < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) return 2;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        if (!send_control(fd, @"hello", @1, @(ProtocolVersion), nil)) return 2;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            @autoreleasepool { serve(fd, editor); }
            dispatch_async(dispatch_get_main_queue(), ^{
                [NSApp stop:nil];
                NSEvent *wake = [NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint
                                                modifierFlags:0 timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0];
                [NSApp postEvent:wake atStart:YES];
            });
        });
        [NSApp run];
        return 0;
    }
}
