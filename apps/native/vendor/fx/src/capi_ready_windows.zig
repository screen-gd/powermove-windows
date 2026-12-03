// Powermove notice: Windows hosts poll the core queues. The C ABI's optional
// Unix readiness socket is unavailable on this platform.
const ReadyNotifier = @This();

reader: ?c_int = null,

/// Creates a notifier for a host that polls its queues.
pub fn init() error{ReadyChannelFailed}!ReadyNotifier {
    return .{};
}

/// Windows hosts do not wait for a readiness byte.
pub fn notify(_: *ReadyNotifier) void {}

/// There is no readiness descriptor to close.
pub fn deinit(_: *ReadyNotifier) void {}
