//! Embeds the icon, version details and manifest in the .exe.
//!
//! That normally takes a resource compiler from Visual Studio or MinGW. The
//! format is small, so we write the object file directly and need neither.

use std::path::Path;

#[path = "src/icon.rs"]
mod icon;

const ICON_SIZES: [usize; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const RT_MANIFEST: u32 = 24;
const ENGLISH_US: u32 = 0x409;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    assert_eq!(
        std::env::var("CARGO_CFG_TARGET_ARCH").as_deref(),
        Ok("x86_64"),
        "only 64-bit x86 Windows is supported"
    );

    let icons: Vec<Vec<u8>> = ICON_SIZES.map(icon::dib).into();
    let group = icon_group(&icons);
    let manifest = std::fs::read("app.manifest").expect("read app.manifest");
    let resources = vec![
        (RT_ICON, icons),
        (RT_GROUP_ICON, vec![group]),
        (RT_VERSION, vec![version_info()]),
        (RT_MANIFEST, vec![manifest]),
    ];

    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("resources.o");
    std::fs::write(&out, object_file(&resources)).expect("write resources.o");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn icon_group(icons: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    push16(&mut out, &[0, 1, icons.len() as u16]);
    for (i, data) in icons.iter().enumerate() {
        let size = ICON_SIZES[i] as u8; // 0 stands for 256
        out.extend([size, size, 0, 0]);
        push16(&mut out, &[1, 32]);
        out.extend((data.len() as u32).to_le_bytes());
        push16(&mut out, &[i as u16 + 1]);
    }
    out
}

/// One node of a VERSIONINFO tree. `text` says whether `value` is a string.
fn version_node(key: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0; 2]; // total length, filled in below
    let length = if text { value.len() / 2 } else { value.len() };
    push16(&mut out, &[length as u16, text.into()]);
    out.extend(utf16(key));
    align4(&mut out);
    out.extend(value);
    for child in children {
        align4(&mut out);
        out.extend(child);
    }
    let total = (out.len() as u16).to_le_bytes();
    out[..2].copy_from_slice(&total);
    out
}

fn version_info() -> Vec<u8> {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let part = |n: &str| -> u32 { std::env::var(n).unwrap().parse().unwrap() };
    let high = part("CARGO_PKG_VERSION_MAJOR") << 16 | part("CARGO_PKG_VERSION_MINOR");
    let low = part("CARGO_PKG_VERSION_PATCH") << 16;
    // VS_FIXEDFILEINFO: signature, structure version, file and product
    // versions, flags mask, flags, OS (NT, Win32), type (app), subtype, date.
    let fixed: Vec<u8> = [
        0xFEEF_04BD,
        0x1_0000,
        high,
        low,
        high,
        low,
        0x3F,
        0,
        0x4_0004,
        1,
        0,
        0,
        0,
    ]
    .iter()
    .flat_map(|n: &u32| n.to_le_bytes())
    .collect();
    let string = |k: &str, v: &str| version_node(k, &utf16(v), true, &[]);
    let table = version_node(
        "040904B0",
        &[],
        true,
        &[
            string("FileDescription", "Lagnosis"),
            string("FileVersion", &version),
            string("OriginalFilename", "Lagnosis.exe"),
            string("ProductName", "Lagnosis"),
            string("ProductVersion", &version),
        ],
    );
    let translation = [0x09, 0x04, 0xB0, 0x04]; // US English, Unicode
    version_node(
        "VS_VERSION_INFO",
        &fixed,
        false,
        &[
            version_node("StringFileInfo", &[], true, &[table]),
            version_node(
                "VarFileInfo",
                &[],
                true,
                &[version_node("Translation", &translation, false, &[])],
            ),
        ],
    )
}

/// A COFF object with a single `.rsrc` section. Resources are numbered from 1
/// within each type, and types must be in ascending order.
fn object_file(resources: &[(u32, Vec<Vec<u8>>)]) -> Vec<u8> {
    const DIRECTORY: usize = 16;
    const ENTRY: usize = 8;
    const LEAF: usize = 16;
    const SUBDIRECTORY: u32 = 0x8000_0000;

    // Three levels of directories (type, number, language), then one leaf per
    // resource, then the data itself.
    let count: usize = resources.iter().map(|(_, items)| items.len()).sum();
    let names_at = DIRECTORY + ENTRY * resources.len();
    let languages_at = names_at + DIRECTORY * resources.len() + ENTRY * count;
    let leaves_at = languages_at + (DIRECTORY + ENTRY) * count;
    let data_at = leaves_at + LEAF * count;

    let directory = |out: &mut Vec<u8>, entries: usize| {
        out.extend([0; 12]);
        push16(out, &[0, entries as u16]);
    };
    let entry = |out: &mut Vec<u8>, id: u32, offset: u32| {
        out.extend(id.to_le_bytes());
        out.extend(offset.to_le_bytes());
    };

    let mut section = Vec::new();
    directory(&mut section, resources.len());
    let mut offset = names_at;
    for (kind, items) in resources {
        entry(&mut section, *kind, offset as u32 | SUBDIRECTORY);
        offset += DIRECTORY + ENTRY * items.len();
    }
    let mut index = 0;
    for (_, items) in resources {
        directory(&mut section, items.len());
        for n in 0..items.len() {
            let at = languages_at + (DIRECTORY + ENTRY) * index;
            entry(&mut section, n as u32 + 1, at as u32 | SUBDIRECTORY);
            index += 1;
        }
    }
    for i in 0..count {
        directory(&mut section, 1);
        entry(&mut section, ENGLISH_US, (leaves_at + LEAF * i) as u32);
    }
    let mut data: Vec<u8> = Vec::new();
    let mut relocations = Vec::new();
    for item in resources.iter().flat_map(|(_, items)| items) {
        relocations.push(section.len() as u32); // the linker adds our address
        section.extend(((data_at + data.len()) as u32).to_le_bytes());
        section.extend((item.len() as u32).to_le_bytes());
        section.extend([0; 8]);
        data.extend(item);
        data.resize(data.len().next_multiple_of(8), 0);
    }
    assert_eq!(section.len(), data_at);
    section.extend(data);

    const HEADERS: usize = 20 + 40;
    let relocations_at = HEADERS + section.len();
    let symbols_at = relocations_at + 10 * relocations.len();

    let mut out = Vec::new();
    push16(&mut out, &[0x8664, 1]); // x86-64, one section
    push32(&mut out, &[0, symbols_at as u32, 1]);
    push16(&mut out, &[0, 0]);

    out.extend(b".rsrc\0\0\0");
    push32(&mut out, &[0, 0, section.len() as u32, HEADERS as u32]);
    push32(&mut out, &[relocations_at as u32, 0]);
    push16(&mut out, &[relocations.len() as u16, 0]);
    push32(&mut out, &[0x4040_0040]); // readable data, 8-byte aligned

    out.extend(section);
    for at in relocations {
        push32(&mut out, &[at, 0]);
        push16(&mut out, &[3]); // IMAGE_REL_AMD64_ADDR32NB
    }
    out.extend(b".rsrc\0\0\0"); // the section's own symbol
    push32(&mut out, &[0]);
    push16(&mut out, &[1, 0]);
    out.extend([3, 0]);
    push32(&mut out, &[4]); // empty string table
    out
}

fn push16(out: &mut Vec<u8>, values: &[u16]) {
    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
}

fn push32(out: &mut Vec<u8>, values: &[u32]) {
    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn align4(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}
