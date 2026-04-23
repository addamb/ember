//! DWARF emission for Ember binaries.
//!
//! Produces minimal-but-valid DWARF 4 sections so `lldb` can set
//! source-line breakpoints (`b file.em:N`) and resolve pc → line
//! in backtraces. Scope:
//!
//!   - `.debug_abbrev`  abbreviation table (CU + subprograms).
//!   - `.debug_info`    one CU with a DW_TAG_subprogram per fn.
//!   - `.debug_line`    pc → (file, line) for every cranelift
//!                      SourceLoc recorded during codegen.
//!   - `.debug_str`     string table for names + paths.
//!
//! Deferred for a later phase: variable locations
//! (`.debug_loc`), type DIEs, inlined-call chains. Line tables +
//! fn names already get 80% of the usable-debugger experience.

use std::path::Path;

use cranelift_module::FuncId;
use gimli::write::{
    Address, AttributeValue, DwarfUnit, EndianVec, LineProgram, LineString,
    RelocateWriter, Relocation as GimliReloc, RelocationTarget, Sections, Writer,
};
use gimli::{Encoding, Format, LittleEndian, LineEncoding, SectionId};
use object::write::{Object, Relocation as ObjReloc, RelocationFlags, SectionId as ObjSectionId, StandardSegment, SymbolId};

/// Per-fn metadata the driver collects during codegen, before
/// handing everything off to `emit`.
pub struct DbgFn {
    pub name: String,
    pub fn_id: FuncId,
    pub size: u64,
    /// `(pc_start, pc_end, line)` triples in fn-relative offsets,
    /// already filtered to drop the cranelift "unset" sentinel
    /// (u32::MAX) before this struct is built.
    pub srclocs: Vec<(u32, u32, u32)>,
}

/// A Writer that tracks gimli relocations so we can translate them
/// into `object::write::Relocation` entries against the real
/// object-file symbol table. `Sections::new` wants the writer to
/// be Clone (it builds one per section from a prototype).
#[derive(Clone)]
struct RelocVec {
    data: EndianVec<LittleEndian>,
    relocs: Vec<GimliReloc>,
}

impl RelocVec {
    fn new() -> Self {
        Self {
            data: EndianVec::new(LittleEndian),
            relocs: Vec::new(),
        }
    }
}

impl RelocateWriter for RelocVec {
    type Writer = EndianVec<LittleEndian>;
    fn writer(&self) -> &Self::Writer { &self.data }
    fn writer_mut(&mut self) -> &mut Self::Writer { &mut self.data }
    fn relocate(&mut self, r: GimliReloc) { self.relocs.push(r); }
}

/// Top-level entry point. Takes the already-finished object file
/// plus the per-fn debug metadata + a map from our internal
/// symbol indexes to `object::write` SymbolIds, and appends the
/// `.debug_*` sections.
pub fn emit(
    obj: &mut Object,
    source_path: &Path,
    fns: &[(DbgFn, SymbolId)],
) -> Result<(), Box<dyn std::error::Error>> {
    let encoding = Encoding {
        format: Format::Dwarf32,
        version: 4,
        address_size: 8,
    };

    let abs_path = std::fs::canonicalize(source_path)
        .unwrap_or_else(|_| source_path.to_path_buf());
    let comp_dir = abs_path.parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let comp_file = abs_path.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "<unknown>.em".to_string());

    let mut line_strings = gimli::write::LineStringTable::default();
    let mut strings = gimli::write::StringTable::default();
    let comp_dir_ls = LineString::new(
        comp_dir.as_bytes(), encoding, &mut line_strings);
    let comp_file_ls = LineString::new(
        comp_file.as_bytes(), encoding, &mut line_strings);

    let mut line_program = LineProgram::new(
        encoding,
        LineEncoding::default(),
        comp_dir_ls.clone(),
        comp_file_ls.clone(),
        None,
    );
    // DWARF 4 treats file index 0 as implicit; we add a single
    // explicit file covering every loc since v1 is single-
    // translation-unit (imports flatten into the main program
    // but lose their original paths by the time we reach codegen).
    let file_id = line_program.add_file(
        comp_file_ls.clone(),
        line_program.default_directory(),
        None,
    );

    // Indexes into `fns` are also used as our internal "symbol"
    // indices when passing Address::Symbol to gimli. Conversion
    // happens later in `apply_relocs` via this mapping.
    for (idx, (f, _sym)) in fns.iter().enumerate() {
        if f.size == 0 || f.srclocs.is_empty() { continue; }
        line_program.begin_sequence(Some(Address::Symbol {
            symbol: idx,
            addend: 0,
        }));
        for (pc_start, _pc_end, line) in &f.srclocs {
            line_program.row().address_offset = u64::from(*pc_start);
            line_program.row().line = u64::from(*line);
            line_program.row().file = file_id;
            line_program.generate_row();
        }
        line_program.end_sequence(f.size);
    }

    let mut dwarf = DwarfUnit::new(encoding);
    dwarf.unit.line_program = line_program;

    // Fill in the root CU DIE.
    let root_id = dwarf.unit.root();
    {
        let root = dwarf.unit.get_mut(root_id);
        root.set(gimli::DW_AT_producer,
            AttributeValue::StringRef(strings.add("ember-build".as_bytes())));
        root.set(gimli::DW_AT_language,
            AttributeValue::Language(gimli::DW_LANG_Rust));
        root.set(gimli::DW_AT_name,
            AttributeValue::StringRef(strings.add(comp_file.as_bytes())));
        root.set(gimli::DW_AT_comp_dir,
            AttributeValue::StringRef(strings.add(comp_dir.as_bytes())));
    }

    // One DW_TAG_subprogram DIE per fn. gimli treats the
    // low_pc/high_pc pair as the fn's address range; attaching
    // them makes lldb resolve `b fn_name` and show symbol+offset
    // in backtraces.
    for (idx, (f, _)) in fns.iter().enumerate() {
        let id = dwarf.unit.add(root_id, gimli::DW_TAG_subprogram);
        let die = dwarf.unit.get_mut(id);
        die.set(gimli::DW_AT_name,
            AttributeValue::StringRef(strings.add(f.name.as_bytes())));
        die.set(gimli::DW_AT_low_pc,
            AttributeValue::Address(Address::Symbol { symbol: idx, addend: 0 }));
        die.set(gimli::DW_AT_high_pc, AttributeValue::Udata(f.size));
    }

    let mut sections = Sections::new(RelocVec::new());
    let mut dwarf_top = gimli::write::Dwarf::new();
    dwarf_top.units.add(dwarf.unit);
    dwarf_top.line_strings = line_strings;
    dwarf_top.strings = strings;
    dwarf_top.write(&mut sections)?;

    // We need the SectionId → object::write::SectionId mapping so
    // gimli's Section-kind relocations land on the right section.
    // Build the sections on the object side first, remember their
    // ids, then apply relocations.
    let mut section_ids: Vec<(SectionId, ObjSectionId, Vec<GimliReloc>)> = Vec::new();
    sections.for_each_mut(|id, writer| -> Result<(), Box<dyn std::error::Error>> {
        let bytes = writer.data.clone().into_vec();
        if bytes.is_empty() { return Ok(()); }
        let obj_sec = obj.add_section(
            obj.segment_name(StandardSegment::Debug).to_vec(),
            id.name().as_bytes().to_vec(),
            object::SectionKind::Debug,
        );
        obj.append_section_data(obj_sec, &bytes, 1);
        let relocs = std::mem::take(&mut writer.relocs);
        section_ids.push((id, obj_sec, relocs));
        Ok(())
    })?;
    // Resolve gimli SectionId → object SectionId for section-
    // target relocations.
    let sec_map: std::collections::HashMap<SectionId, ObjSectionId> =
        section_ids.iter().map(|(g, o, _)| (*g, *o)).collect();
    for (_gid, obj_sec, relocs) in section_ids {
        for r in relocs {
            apply_reloc(obj, obj_sec, r, &sec_map, fns)?;
        }
    }
    Ok(())
}

fn apply_reloc(
    obj: &mut Object,
    section: ObjSectionId,
    r: GimliReloc,
    sec_map: &std::collections::HashMap<SectionId, ObjSectionId>,
    fns: &[(DbgFn, SymbolId)],
) -> Result<(), Box<dyn std::error::Error>> {
    let size_bits = (r.size * 8) as u8;
    match r.target {
        RelocationTarget::Symbol(idx) => {
            let (_, sym) = fns.get(idx)
                .ok_or_else(|| format!(
                    "DWARF reloc: symbol index {} out of range ({} fns)",
                    idx, fns.len()))?;
            obj.add_relocation(section, ObjReloc {
                offset: r.offset as u64,
                symbol: *sym,
                addend: r.addend,
                flags: RelocationFlags::Generic {
                    kind: object::RelocationKind::Absolute,
                    encoding: object::RelocationEncoding::Generic,
                    size: size_bits,
                },
            })?;
        }
        RelocationTarget::Section(gid) => {
            // object::write doesn't accept section-valued
            // relocations directly in `add_relocation`; we need
            // the section's own symbol (Section-kind symbols).
            // Get or create the per-section symbol.
            let obj_sec = *sec_map.get(&gid).ok_or_else(|| format!(
                "DWARF reloc: unknown target section {:?}", gid))?;
            let sym = obj.section_symbol(obj_sec);
            obj.add_relocation(section, ObjReloc {
                offset: r.offset as u64,
                symbol: sym,
                addend: r.addend,
                flags: RelocationFlags::Generic {
                    kind: object::RelocationKind::Absolute,
                    encoding: object::RelocationEncoding::Generic,
                    size: size_bits,
                },
            })?;
        }
    }
    Ok(())
}
