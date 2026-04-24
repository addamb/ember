// fib42.zig — benchmark: recursive fib(42) in Zig.
// Expected output: 267914296

const std = @import("std");

fn fib(n: i64) callconv(.c) i64 {
    if (n < 2) return n;
    return fib(n - 1) + fib(n - 2);
}

pub fn main() !void {
    // Read the "42" through a volatile pointer so release-fast can't
    // constant-fold fib(42) at compile time — the Zig analogue of
    // Rust's std::hint::black_box.
    var n: i64 = 42;
    const p: *volatile i64 = &n;
    const result = fib(p.*);

    const stdout_file = std.fs.File.stdout();
    var buf: [32]u8 = undefined;
    const s = try std.fmt.bufPrint(&buf, "{}\n", .{result});
    try stdout_file.writeAll(s);
}
