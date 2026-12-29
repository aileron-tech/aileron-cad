//! Input discovery and reads shared by rendering and CadQuery export.
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use acadrust::document::CadDocument;
use acadrust::io::dwg::{DwgReadOptions, DwgReader};
use acadrust::io::dxf::{DxfReader, DxfReaderConfiguration};

use crate::dxf;
use crate::format::{detect_format, CadFormat};

pub(crate) fn collect_drawings(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        if let Ok(rd) = std::fs::read_dir(p) {
            let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for e in entries {
                collect_drawings(&e, out);
            }
        }
    } else if p
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(CadFormat::is_supported_extension)
    {
        out.push(p.to_path_buf());
    }
}

/// Identify the format by content first, falling back to the filename extension.
pub fn format_of(path: &Path) -> CadFormat {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let slice = &head[..read];
    let ext = path.extension().and_then(|e| e.to_str());

    // ZIP container paired with `.3mf` extension
    if slice.starts_with(b"PK\x03\x04") && ext.is_some_and(|e| e.eq_ignore_ascii_case("3mf")) {
        return CadFormat::ThreeMf;
    }

    detect_format(slice)
        .or_else(|| ext.and_then(CadFormat::from_extension))
        .unwrap_or(CadFormat::Dwg)
}

/// Read a DWG or DXF file into a document. Both readers run in failsafe mode, and a
/// panic inside the parser is caught: a malformed file becomes an error, not a crash.
pub(crate) fn read_document(path: &Path, format: CadFormat) -> Result<CadDocument, String> {
    let read = match format {
        CadFormat::Dwg => {
            let mut reader = DwgReader::from_file_with_options(path, DwgReadOptions::failsafe())
                .map_err(|e| format!("open: {e}"))?;
            std::panic::catch_unwind(AssertUnwindSafe(move || reader.read()))
        }
        CadFormat::Dxf => {
            let reader = DxfReader::from_file(path)
                .map_err(|e| format!("open: {e}"))?
                .with_configuration(DxfReaderConfiguration {
                    failsafe: true,
                    default_encoding: None,
                });
            std::panic::catch_unwind(AssertUnwindSafe(move || {
                reader.read().or_else(|original| {
                    let Some(data) = dxf::without_comments(path) else {
                        return Err(original);
                    };
                    let doc = DxfReader::from_reader(std::io::Cursor::new(data))?.read()?;
                    eprintln!(
                        "{}: ignored nonstandard DXF COMMENT records",
                        path.display()
                    );
                    Ok(doc)
                })
            }))
        }
        other => {
            return Err(format!(
                "{} is not an AutoCAD DWG/DXF document",
                other.display_name()
            ))
        }
    };
    match read {
        Ok(Ok(doc)) => Ok(doc),
        Ok(Err(e)) => Err(format!("read: {e}")),
        Err(_) => Err("read: parser panicked (caught)".to_string()),
    }
}
