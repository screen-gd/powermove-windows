// Powermove notice: the Windows libfx build uses the C ABI's host services.
const builtin = @import("builtin");

pub const is_wasm = builtin.target.os.tag == .wasi;
pub const windows_libfx = builtin.os.tag == .windows and @import("build_options").libfx;
