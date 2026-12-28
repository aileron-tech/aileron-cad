//! Resolve modern DWG AcDs records by entity handle. Physical storage order
//! includes previous saves and is unrelated to the block traversal order.
use std::collections::HashMap;

fn number(data: &[u8], start: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(start..start + 4)?.try_into().ok()?) as usize)
}

fn payload(data: &[u8], pages: &HashMap<usize, &[u8]>) -> Option<Vec<u8>> {
    let size = number(data, 0)?;
    if size != 0xbb106bb1 {
        return Some(data.get(4..4 + size)?.to_vec());
    }
    let total = number(data, 4)?;
    let count = number(data, 12)?;
    if count > pages.len() {
        return None;
    }
    let mut result = Vec::new();
    for index in 0..count {
        let page = pages.get(&number(data, 36 + index * 8)?)?;
        let n = number(data, 40 + index * 8)?;
        if number(page, 48)? != total || number(page, 56)? != result.len() || number(page, 72)? != n
        {
            return None;
        }
        result.extend_from_slice(page.get(80..80 + n)?);
    }
    (result.len() == total).then_some(result)
}

pub(super) fn by_handle(data: &[u8]) -> HashMap<u64, Vec<u8>> {
    let mut pages = HashMap::new();
    let mut segments = Vec::new();
    for pos in (0..data.len().saturating_sub(48)).step_by(128) {
        let part = &data[pos..];
        if &part[..2] != b"\xac\xd5" {
            continue;
        }
        if let Some(id) = number(part, 8) {
            match &part[2..8] {
                b"blob01" => {
                    pages.insert(id, part);
                }
                b"_data_" => {
                    if let Some(segment) = number(part, 16).and_then(|n| part.get(48..n)) {
                        segments.push((id, segment));
                    }
                }
                _ => {}
            }
        }
    }
    segments.sort_by_key(|s| s.0);
    let mut bodies = HashMap::new();
    for (_, segment) in segments {
        let records = segment
            .chunks_exact(20)
            .take_while(|r| r[..8] == [20, 0, 0, 0, 1, 0, 0, 0]);
        let base = (records.clone().count() * 20).next_multiple_of(16);
        for r in records {
            let Some(blob) = number(r, 16)
                .and_then(|offset| segment.get(base + offset..))
                .and_then(|d| payload(d, &pages))
            else {
                continue;
            };
            if blob.starts_with(b"ASM BinaryFile") || blob.starts_with(b"ACIS BinaryFile") {
                let mut handle = [0; 8];
                handle.copy_from_slice(&r[8..16]);
                bodies.insert(u64::from_le_bytes(handle), blob);
            }
        }
    }
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;
    /* REQ-CLI-058: AcDs maps by handle and offset rather than entity order. */
    #[test]
    fn reversed_sab_records_and_invalid_offsets() {
        let mut segment = vec![0u8; 144];
        segment[..8].copy_from_slice(b"\xac\xd5_data_");
        segment[16] = 144;
        for (i, key, offset) in [(48, 3, 20), (68, 5, 0)] {
            segment[i] = 20;
            segment[i + 4] = 1;
            segment[i + 8] = key;
            segment[i + 16] = offset;
        }
        segment[96] = 16;
        segment[100..116].copy_from_slice(b"ASM BinaryFileAA");
        segment[116] = 16;
        segment[120..136].copy_from_slice(b"ASM BinaryFileBB");
        let bodies = by_handle(&segment);
        assert_eq!(bodies[&3], b"ASM BinaryFileBB");
        assert_eq!(bodies[&5], b"ASM BinaryFileAA");
        segment[64..68].fill(255);
        assert!(!by_handle(&segment).contains_key(&3));
    }
}
