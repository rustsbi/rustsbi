use alloc::{vec, vec::Vec};
use fdt::Fdt;

use crate::format::{HEADER_SIZE, Header, MAGIC, RESERVATION_ENTRY_SIZE, SUPPORTED_VERSION};
use crate::plan::MAX_FDT_DEPTH;
use crate::writer::{StringTableAppend, StructureWriter, encode_cells, pad_to};
use crate::{
    Error, Reservation, parser_copy_if_needed, prepare_next_stage, set_total_size,
    status_is_enabled,
};

#[test]
fn adds_reserved_memory_using_root_cell_widths() {
    let source = fixture(1, 1, false);
    let reservation = Reservation::new(0x1000, 0x2000);
    let output = prepare_next_stage(source, Some(reservation), &[]).unwrap();
    let fdt = Fdt::new(&output).unwrap();
    let parent = fdt.find_node("/reserved-memory").unwrap();
    assert_eq!(property_u32(parent, "#address-cells"), 1);
    assert_eq!(property_u32(parent, "#size-cells"), 1);
    assert!(parent.property("ranges").is_some());
    let node = fdt.find_node("/reserved-memory/mmode_resv1@1000").unwrap();
    let region = node.reg().unwrap().next().unwrap();
    assert_eq!(region.starting_address as usize, 0x1000);
    assert_eq!(region.size, Some(0x2000));
    assert!(node.property("no-map").is_some());
}

#[test]
fn adds_child_to_existing_reserved_memory() {
    let source = fixture(2, 2, true);
    let output =
        prepare_next_stage(source, Some(Reservation::new(0x1_0000_0000, 0x4000)), &[]).unwrap();
    let fdt = Fdt::new(&output).unwrap();
    assert!(fdt.find_node("/reserved-memory/keep@2000").is_some());
    let node = fdt
        .find_node("/reserved-memory/mmode_resv1@100000000")
        .unwrap();
    let region = node.reg().unwrap().next().unwrap();
    assert_eq!(region.starting_address as usize, 0x1_0000_0000);
    assert_eq!(region.size, Some(0x4000));
}

#[test]
fn rejects_an_already_generated_firmware_reservation() {
    let source = fixture(2, 2, false);
    let reservation = Reservation::new(0x1_0000_0000, 0x4000);
    let output = prepare_next_stage(source, Some(reservation), &[]).unwrap();
    assert_eq!(
        prepare_next_stage(output, Some(reservation), &[]),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn replaces_only_the_node_at_the_exact_path() {
    let source = fixture(2, 2, false);
    let output = prepare_next_stage(source, None, &["/soc/clint@2000000"]).unwrap();
    let fdt = Fdt::new(&output).unwrap();
    assert!(fdt.find_node("/soc").is_some());
    assert!(fdt.find_node("/soc/clint@2000000").is_none());
    assert!(fdt.find_node("/other-bus/clint@2000000").is_some());
}

#[test]
fn rejects_relative_hidden_node_path() {
    let source = fixture(2, 2, false);
    assert_eq!(
        prepare_next_stage(source, None, &["clint@2000000"]),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn adds_reservation_and_replaces_node_in_one_rewrite() {
    let source = fixture(2, 2, false);
    let output = prepare_next_stage(
        source,
        Some(Reservation::new(0x1_0000_0000, 0x4000)),
        &["/soc/clint@2000000"],
    )
    .unwrap();
    let fdt = Fdt::new(&output).unwrap();
    assert!(
        fdt.find_node("/reserved-memory/mmode_resv1@100000000")
            .is_some()
    );
    assert!(fdt.find_node("/soc/clint@2000000").is_none());
}

#[test]
fn rejects_value_that_does_not_fit_one_cell() {
    let source = fixture(1, 1, false);
    assert_eq!(
        prepare_next_stage(source, Some(Reservation::new(0x1_0000_0000, 0x1000)), &[]),
        Err(Error::Overflow)
    );
}

#[test]
fn rejects_malformed_structure_without_panicking() {
    let mut source = fixture(2, 2, false);
    let structure_offset = Header::parse(&source).unwrap().struct_offset as usize;
    source[structure_offset..structure_offset + 4].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
    assert_eq!(
        prepare_next_stage(source, None, &[]),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn rejects_unsupported_header_version() {
    let mut source = fixture(2, 2, false);
    let mut header = Header::parse(&source).unwrap();
    header.version = SUPPORTED_VERSION - 1;
    header.write_to(&mut source).unwrap();
    assert_eq!(
        prepare_next_stage(source.clone(), None, &[]),
        Err(Error::InvalidFdt)
    );

    header.version = SUPPORTED_VERSION;
    header.last_comp_version = SUPPORTED_VERSION + 1;
    header.write_to(&mut source).unwrap();
    assert_eq!(
        prepare_next_stage(source, None, &[]),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn rejects_short_cell_width_property() {
    let mut strings = StringTableAppend::new(0);
    let address_cells = strings.append("#address-cells").unwrap();
    let mut structure = StructureWriter::new();
    structure.begin_node("").unwrap();
    structure.property(address_cells, &[0, 0]).unwrap();
    structure.end_node();
    structure.end();

    assert_eq!(
        crate::plan::validate_structure(&structure.into_bytes(), &strings.into_bytes()),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn rejects_incomplete_reg_tuple() {
    let mut strings = StringTableAppend::new(0);
    let reg = strings.append("reg").unwrap();
    let mut structure = StructureWriter::new();
    structure.begin_node("").unwrap();
    structure.begin_node("memory@0").unwrap();
    structure.property(reg, &[0; 4]).unwrap();
    structure.end_node();
    structure.end_node();
    structure.end();

    assert_eq!(
        crate::plan::validate_structure(&structure.into_bytes(), &strings.into_bytes()),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn rejects_properties_after_children() {
    let mut strings = StringTableAppend::new(0);
    let model = strings.append("model").unwrap();
    let mut structure = StructureWriter::new();
    structure.begin_node("").unwrap();
    structure.begin_node("child").unwrap();
    structure.end_node();
    structure.property(model, b"invalid\0").unwrap();
    structure.end_node();
    structure.end();

    assert_eq!(
        crate::plan::validate_structure(&structure.into_bytes(), &strings.into_bytes()),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn accepts_max_depth_and_rejects_deeper_nesting() {
    let mut valid = StructureWriter::new();
    for index in 0..MAX_FDT_DEPTH {
        valid
            .begin_node(if index == 0 { "" } else { "node" })
            .unwrap();
    }
    for _ in 0..MAX_FDT_DEPTH {
        valid.end_node();
    }
    valid.end();
    assert_eq!(
        crate::plan::validate_structure(&valid.into_bytes(), &[]),
        Ok(None)
    );

    let mut too_deep = StructureWriter::new();
    for index in 0..=MAX_FDT_DEPTH {
        too_deep
            .begin_node(if index == 0 { "" } else { "node" })
            .unwrap();
    }
    assert_eq!(
        crate::plan::validate_structure(&too_deep.into_bytes(), &[]),
        Err(Error::InvalidFdt)
    );
}

#[test]
fn parser_copy_rejects_fdt_without_root_node() {
    let mut structure = StructureWriter::new();
    structure.end();
    let dtb = assemble_dtb(&structure.into_bytes(), &[]);
    assert_eq!(parser_copy_if_needed(&dtb), Err(Error::InvalidFdt));
}

#[test]
fn set_total_size_checks_capacity_and_updates_header() {
    let mut output = fixture(2, 2, false);
    let original_len = output.len();

    assert_eq!(
        set_total_size(&mut output, original_len - 1),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(
        Header::parse(&output).unwrap().total_size as usize,
        original_len
    );

    set_total_size(&mut output, original_len).unwrap();
    assert_eq!(
        Header::parse(&output).unwrap().total_size as usize,
        original_len
    );

    let enlarged = original_len + 1024;
    set_total_size(&mut output, enlarged).unwrap();
    assert_eq!(
        Header::parse(&output).unwrap().total_size as usize,
        enlarged
    );
}

#[test]
fn status_accepts_enabled_values_and_defaults_to_enabled() {
    assert!(status_is_enabled(None));
    assert!(status_is_enabled(Some(b"ok\0")));
    assert!(status_is_enabled(Some(b"okay\0")));
    assert!(!status_is_enabled(Some(b"disabled\0")));
}

fn property_u32(node: fdt::node::FdtNode<'_, '_>, name: &str) -> u32 {
    let value: [u8; 4] = node.property(name).unwrap().value.try_into().unwrap();
    u32::from_be_bytes(value)
}

fn assemble_dtb(structure: &[u8], strings: &[u8]) -> Vec<u8> {
    let mut output = vec![0; HEADER_SIZE];
    let mem_rsvmap_offset = output.len() as u32;
    output.extend_from_slice(&[0; RESERVATION_ENTRY_SIZE]);
    let struct_offset = output.len() as u32;
    output.extend_from_slice(structure);
    let strings_offset = output.len() as u32;
    output.extend_from_slice(strings);
    pad_to(&mut output, 4);
    let header = Header {
        magic: MAGIC,
        total_size: output.len() as u32,
        struct_offset,
        strings_offset,
        mem_rsvmap_offset,
        version: SUPPORTED_VERSION,
        last_comp_version: SUPPORTED_VERSION - 1,
        boot_cpuid_phys: 0,
        strings_size: strings.len() as u32,
        struct_size: structure.len() as u32,
    };
    header.write_to(&mut output).unwrap();
    output
}

fn fixture(address_cells: u32, size_cells: u32, existing_reserved: bool) -> Vec<u8> {
    let mut strings = StringTableAppend::new(0);
    let address_name = strings.append("#address-cells").unwrap();
    let size_name = strings.append("#size-cells").unwrap();
    let ranges_name = strings.append("ranges").unwrap();
    let reg_name = strings.append("reg").unwrap();

    let mut structure = StructureWriter::new();
    structure.begin_node("").unwrap();
    structure
        .property(address_name, &address_cells.to_be_bytes())
        .unwrap();
    structure
        .property(size_name, &size_cells.to_be_bytes())
        .unwrap();
    if existing_reserved {
        structure.begin_node("reserved-memory").unwrap();
        structure
            .property(address_name, &address_cells.to_be_bytes())
            .unwrap();
        structure
            .property(size_name, &size_cells.to_be_bytes())
            .unwrap();
        structure.property(ranges_name, &[]).unwrap();
        structure.begin_node("keep@2000").unwrap();
        let mut reg = Vec::new();
        encode_cells(&mut reg, 0x2000, address_cells).unwrap();
        encode_cells(&mut reg, 0x1000, size_cells).unwrap();
        structure.property(reg_name, &reg).unwrap();
        structure.end_node();
        structure.end_node();
    }
    structure.begin_node("soc").unwrap();
    structure.begin_node("clint@2000000").unwrap();
    structure.end_node();
    structure.end_node();
    structure.begin_node("other-bus").unwrap();
    structure.begin_node("clint@2000000").unwrap();
    structure.end_node();
    structure.end_node();
    structure.end_node();
    structure.end();

    assemble_dtb(&structure.into_bytes(), &strings.into_bytes())
}
