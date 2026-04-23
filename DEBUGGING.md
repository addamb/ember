# Debugging Ember programs

## Status at a glance

| | status |
| --- | --- |
| Fn symbols in backtraces (macOS) | **works** — Phase 8 |
| `lldb b fn_name` | **works** — Phase 8 |
| DWARF in the `.o` file | **works** — Phase 24 (full `.debug_info` + `.debug_line`) |
| `lldb b file.em:N` on final binary, Linux | **should work** (untested on this macOS-only box) |
| `lldb b file.em:N` on final binary, macOS | **limited** — see below |
| Local variable inspection (`p n`) | not yet — needs `DW_TAG_variable` DIEs |

## What works today

### Named backtraces

Phase 8 exports every Ember fn as a global symbol so `lldb` resolves
pc → fn name without any debug info:

```
(lldb) breakpoint set --name fib__acc
(lldb) run
(lldb) bt
  frame #0: fib__acc
  frame #1: fib
  frame #2: __ember_main
  frame #3: main
```

This alone covers ~80% of typical debugging — you know *where* you
are, and can step through from there.

### Line tables in the `.o` file

Phase 24's gimli-based emitter produces full, valid DWARF in the
object file. `dwarfdump` confirms:

```
$ dwarfdump /tmp/fib_dwarf.o | head -20
DW_TAG_compile_unit
  DW_AT_producer  ("ember-build")
  DW_AT_language  (DW_LANG_Rust)
  DW_AT_name      ("fib.em")
  DW_AT_comp_dir  ("/Users/.../tests/programs")

DW_TAG_subprogram  DW_AT_name ("fib")        low_pc=0x0  high_pc=0x18
DW_TAG_subprogram  DW_AT_name ("fib__acc")   low_pc=0x0  high_pc=0x3c

$ dwarfdump --debug-line /tmp/fib_dwarf.o
Address    Line   File
0x10       5      fib.em
0x1c       8      fib.em
0x2c       6      fib.em
```

Source-line correlation (for debuggers, profilers, anything that
reads DWARF directly off the `.o`) works today.

## macOS limitation: stabs + `.dSYM` chain

Apple's debug-info flow on macOS:

```
.c --(clang -g)--> .o  (DWARF + stabs symbols: N_OSO / N_SO / N_FUN)
.o --(ld)-------> binary (DWARF stripped; stabs preserved)
binary --(dsymutil)--> .dSYM (reads stabs, finds .o, extracts DWARF)
```

`lldb` then looks at the binary, finds its `.dSYM` next to it, and
loads DWARF from there.

**The gap**: cranelift-object (upstream, v0.120) doesn't emit
`N_STAB` symbols — there's an explicit
`// TODO: N_STAB` in `object-0.36.7/src/write/macho.rs:807`. Without
stabs in the symbol table, `ld` has no reference to the original
`.o`'s debug info; the linker strips it unilaterally; dsymutil comes
up empty.

**Impact**: `lldb b file.em:10` on the final binary reports "no
locations (pending)" on macOS. Source-line breakpoints by fn
name (`b fib__acc`) still work via the exported symbol table.

**Workarounds until upstream fixes this**:

1. **Correlate manually via `dwarfdump`**. Read the line number
   table off the `.o` file and cross-reference fn symbols from
   `nm <binary>` to set breakpoints by absolute address:

   ```
   $ dwarfdump --debug-line prog.o | grep -E "fib\.em|Address"
   Address    Line   File
   0x10       5      fib.em
   ...

   $ nm <binary> | grep fib__acc
   0x0000000100000860 T _fib__acc

   # absolute pc for fib.em:5 inside fib__acc = 0x100000860 + 0x10
   (lldb) b -a 0x100000870
   ```

2. **Build with `EMBER_DUMP_LINES=1`** (Phase 15) for a
   human-readable version of the same mapping, printed to stderr
   at build time:

   ```
   $ EMBER_DUMP_LINES=1 ember-build fib.em -o fib
   --- line table: fib__acc ---
     pc 0x10..0x18  line 5
     pc 0x1c..0x20  line 8
     pc 0x28..0x2c  line 8
     pc 0x2c..0x3c  line 6
   ```

3. **Use Linux** for source-line debugging if available. GNU `ld`
   keeps DWARF in the binary by default.

## Full-fix path (deferred)

Landing macOS source-line breakpoints end-to-end requires one of:

- **Upstream**: add stabs support to `object-0.36` (or a newer
  version). Estimated ~200 LOC of Mach-O symbol-table work on
  the write side.
- **Local fork**: patch cranelift-object to emit stabs ourselves.
  Same work, in our tree.
- **Post-link rewriter**: parse the final Mach-O binary, inject a
  `__DWARF` segment + UUID load command + stabs. Bypasses
  cranelift-object entirely, but needs a correct Mach-O writer
  on our end. Also ~300 LOC.

Phase 24's DWARF emission is the foundation any of these would
consume — the info is all there, just not reaching `lldb`'s eyes
on macOS yet.
