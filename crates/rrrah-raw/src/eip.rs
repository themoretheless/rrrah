//! Bounded EIP package inventory. This does not render Capture One adjustments.
//! Source storage is borrowed; RAW inflation uses a managed output buffer.
//! Nothing is written to the filesystem.
use std::{collections::HashSet, io::Cursor};

const MAX_ENTRIES: usize = 64;
const MAX_DIRECTORY_BYTES: usize = 64 * 1024;
const MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum EipError {
    #[error("invalid EIP package: {0}")]
    Invalid(&'static str),
    #[error("invalid EIP ZIP: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Memory(#[from] rrrah_core::BufferError),
    #[error("EIP payload I/O or CRC failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("EIP operation cancelled")]
    Cancelled,
    #[error(transparent)]
    Decode(#[from] crate::DecodeError),
    #[error("EIP RAW member has no in-memory native decoder: {0}")]
    UnsupportedRaw(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EipEntry {
    pub name: String,
    pub bytes: u64,
    pub compressed_bytes: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EipManifest {
    pub entries: Vec<EipEntry>,
    pub raw_index: usize,
}

#[derive(Debug)]
pub struct EipRaw {
    pub manifest: EipManifest,
    pub bytes: rrrah_core::SharedBuffer<u8>,
}

/// Inflates only the unique RAW candidate into budgeted immutable storage.
/// Caller retains ownership/accounting of the borrowed package. ZIP metadata
/// and codec scratch are bounded separately; these are not total RSS accounting.
/// Assets/settings are inventoried but never silently applied to the RAW.
pub fn read_eip_raw(
    bytes: &[u8],
    budget: &rrrah_core::MemoryBudget,
    cancelled: &dyn Fn() -> bool,
) -> Result<EipRaw, EipError> {
    use std::io::Read;
    if cancelled() {
        return Err(EipError::Cancelled);
    }
    let manifest = inspect_eip(bytes)?;
    if cancelled() {
        return Err(EipError::Cancelled);
    }
    let length = usize::try_from(manifest.entries[manifest.raw_index].bytes)
        .map_err(|_| EipError::Invalid("RAW length overflow"))?;
    let mut reservation = budget.try_reserve(0)?;
    let initial = length.min(64 * 1024);
    let mut output = Vec::new();
    if initial > 0 {
        reservation.ensure_bytes(initial as u64)?;
        output
            .try_reserve_exact(initial)
            .map_err(rrrah_core::BufferError::Allocate)?;
        reservation.ensure_bytes(output.capacity() as u64)?;
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut raw = archive.by_index(manifest.raw_index)?;
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        if cancelled() {
            return Err(EipError::Cancelled);
        }
        let n = raw.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let next_len = output
            .len()
            .checked_add(n)
            .filter(|&len| len <= length)
            .ok_or(EipError::Invalid("RAW payload length mismatch"))?;
        if next_len > output.capacity() {
            let target_cap = next_len.checked_next_power_of_two().unwrap_or(length).min(length);
            reservation.ensure_bytes(target_cap as u64)?;
            output
                .try_reserve_exact(target_cap - output.len())
                .map_err(rrrah_core::BufferError::Allocate)?;
            reservation.ensure_bytes(output.capacity() as u64)?;
        }
        output.extend_from_slice(&chunk[..n]);
    }
    if cancelled() {
        return Err(EipError::Cancelled);
    }
    if output.len() != length {
        return Err(EipError::Invalid("RAW payload length mismatch"));
    }
    Ok(EipRaw {
        manifest,
        bytes: reservation.try_adopt(output)?,
    })
}

#[derive(Debug)]
pub struct EipSensor {
    pub manifest: EipManifest,
    pub decoded: crate::DecodeOutput,
    /// Inner RAW recipe; a package cache key must also fingerprint the complete EIP.
    pub raw_recipe: rrrah_core::MosaicRecipeManifest,
}

fn read_package_with_budget(
    request: &crate::DecodeRequest,
    budget: &rrrah_core::MemoryBudget,
) -> Result<crate::bounded_io::SourceBuffer, EipError> {
    request.check_cancelled()?;
    if request.image_index != 0 {
        return Err(crate::DecodeError::UnsupportedImageIndex {
            index: request.image_index,
        }
        .into());
    }
    let mut bounded = request.clone();
    bounded.memory_budget = Some(budget.clone());
    Ok(crate::bounded_io::read_bounded(&bounded)?)
}

/// Read a package from disk with both ZIP source and inflated RAW charged to
/// the supplied root. The package allocation is released before returning.
pub fn read_eip_raw_with_budget(
    request: &crate::DecodeRequest,
    budget: &rrrah_core::MemoryBudget,
) -> Result<EipRaw, EipError> {
    let source = read_package_with_budget(request, budget)?;
    read_eip_raw(&source, budget, &|| {
        request
            .cancellation
            .as_ref()
            .is_some_and(crate::GenerationToken::is_cancelled)
    })
}

/// Probe the inner RAW metadata from an EIP package without decoding pixels.
/// Capture One settings, masks, and ICC/LCC assets are not interpreted.
pub fn probe_eip_file_sensor(request: &crate::DecodeRequest) -> Result<crate::RawMetadataProbe, EipError> {
    use crate::camtiff::NativeCameraDecoder;
    request.check_cancelled()?;
    let budget = request
        .memory_budget
        .as_ref()
        .ok_or(EipError::Invalid("sensor import requires a memory budget"))?;
    let source = read_package_with_budget(request, budget)?;
    let raw = extract_eip_sensor_raw(&source, request)?;
    drop(source);
    request.check_cancelled()?;
    let name = &raw.manifest.entries[raw.manifest.raw_index].name;
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if extension == "mrw" {
        return Ok(crate::NativeMrwDecoder.probe_source(request, raw.bytes)?);
    }
    if extension == "crw" {
        return Ok(crate::NativeCrwDecoder.probe_source(request, raw.bytes)?);
    }
    if extension == "cr3" {
        return Ok(crate::NativeCr3Decoder.probe_source(request, raw.bytes)?);
    }
    if matches!(extension.as_str(), "dng" | "gpr") {
        return Ok(crate::NativeDngDecoder.probe_source(request, raw.bytes)?);
    }
    let format = eip_camera_format(name, &raw.bytes)?;
    Ok(NativeCameraDecoder::new(format).probe_source(request, raw.bytes)?)
}

/// File-based sensor import charging package, inflated RAW and decoded sensor
/// to the request's required shared root. Does not apply Capture One edits.
pub fn decode_eip_file_sensor(request: &crate::DecodeRequest) -> Result<EipSensor, EipError> {
    let started = std::time::Instant::now();
    request.check_cancelled()?;
    let budget = request
        .memory_budget
        .as_ref()
        .ok_or(EipError::Invalid("sensor import requires a memory budget"))?;
    let source = read_package_with_budget(request, budget)?;
    let raw = extract_eip_sensor_raw(&source, request)?;
    drop(source);
    decode_eip_raw_sensor(raw, request, started)
}

fn extract_eip_sensor_raw(bytes: &[u8], request: &crate::DecodeRequest) -> Result<EipRaw, EipError> {
    request.check_cancelled()?;
    if request.image_index != 0 {
        return Err(crate::DecodeError::UnsupportedImageIndex {
            index: request.image_index,
        }
        .into());
    }
    let budget = request
        .memory_budget
        .as_ref()
        .ok_or(EipError::Invalid("sensor import requires a memory budget"))?;
    let cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(crate::GenerationToken::is_cancelled)
    };
    let inventory = inspect_eip(bytes)?;
    let candidate = &inventory.entries[inventory.raw_index].name;
    let extension = candidate
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(
        extension.as_str(),
        "mrw"
            | "cr3"
            | "crw"
            | "dng"
            | "gpr"
            | "iiq"
            | "mos"
            | "cr2"
            | "nef"
            | "nrw"
            | "arw"
            | "sr2"
            | "srf"
            | "orf"
            | "pef"
            | "ptx"
            | "rw2"
            | "rwl"
            | "raf"
            | "erf"
            | "kdc"
            | "srw"
            | "3fr"
            | "fff"
            | "dcr"
            | "dcs"
            | "raw"
    ) {
        return Err(EipError::UnsupportedRaw(candidate.clone()));
    }
    read_eip_raw(bytes, budget, &cancelled)
}

/// Explicit sensor-only import. Capture One settings, masks and ICC/LCC assets
/// are inventoried but not interpreted; this is not authored appearance reproduction.
/// Source package bytes are borrowed. RAW inflation and sensor output share the
/// request's required memory budget, and the inflated source is released before return.
pub fn decode_eip_sensor(bytes: &[u8], request: &crate::DecodeRequest) -> Result<EipSensor, EipError> {
    let started = std::time::Instant::now();
    let raw = extract_eip_sensor_raw(bytes, request)?;
    decode_eip_raw_sensor(raw, request, started)
}

fn decode_eip_raw_sensor(
    raw: EipRaw,
    request: &crate::DecodeRequest,
    total_started: std::time::Instant,
) -> Result<EipSensor, EipError> {
    use crate::camtiff::NativeCameraDecoder;
    request.check_cancelled()?;
    let name = &raw.manifest.entries[raw.manifest.raw_index].name;
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if extension == "mrw" {
        let source_open = total_started.elapsed();
        let raw_recipe = crate::RawDecoder::mosaic_recipe(&crate::NativeMrwDecoder, request)?;
        let decoded =
            crate::NativeMrwDecoder.decode_source(request, raw.bytes, source_open, total_started)?;
        return Ok(EipSensor {
            manifest: raw.manifest,
            decoded,
            raw_recipe,
        });
    }
    if extension == "crw" {
        let source_open = total_started.elapsed();
        let raw_recipe = crate::RawDecoder::mosaic_recipe(&crate::NativeCrwDecoder, request)?;
        let decoded =
            crate::NativeCrwDecoder.decode_source(request, raw.bytes, source_open, total_started)?;
        return Ok(EipSensor {
            manifest: raw.manifest,
            decoded,
            raw_recipe,
        });
    }
    if extension == "cr3" {
        let source_open = total_started.elapsed();
        let decoded =
            crate::NativeCr3Decoder.decode_source(request, raw.bytes, source_open, total_started)?;
        return Ok(EipSensor {
            manifest: raw.manifest,
            decoded,
            raw_recipe: crate::NATIVE_EOS_R8_MOSAIC_CONTRACT_1,
        });
    }
    if matches!(extension.as_str(), "dng" | "gpr") {
        let source_open = total_started.elapsed();
        let decoded =
            crate::NativeDngDecoder.decode_source(request, raw.bytes, source_open, total_started)?;
        return Ok(EipSensor {
            manifest: raw.manifest,
            decoded,
            raw_recipe: crate::NATIVE_DNG_MOSAIC_CONTRACT_1,
        });
    }
    let format = eip_camera_format(name, &raw.bytes)?;
    let source_open = total_started.elapsed();
    let decoded =
        NativeCameraDecoder::new(format).decode_source(request, raw.bytes, source_open, total_started)?;
    Ok(EipSensor {
        manifest: raw.manifest,
        decoded,
        raw_recipe: format.recipe(),
    })
}

fn eip_camera_format(name: &str, bytes: &[u8]) -> Result<crate::camtiff::CameraFormat, EipError> {
    use crate::camtiff::CameraFormat;
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    Ok(match extension.as_str() {
        "iiq" => CameraFormat::Iiq,
        "mos" => CameraFormat::Mos,
        "cr2" => CameraFormat::Cr2,
        "nef" => CameraFormat::Nef,
        "nrw" => CameraFormat::Nrw,
        "arw" | "sr2" => CameraFormat::Arw,
        "srf" => CameraFormat::Srf,
        "orf" => CameraFormat::Orf,
        "pef" | "ptx" => CameraFormat::Pef,
        "rw2" | "rwl" => CameraFormat::Rw2,
        "raf" => CameraFormat::Raf,
        "erf" => CameraFormat::Erf,
        "kdc" => CameraFormat::Kdc,
        "srw" => CameraFormat::Srw,
        "3fr" => CameraFormat::ThreeFr,
        "fff" => CameraFormat::Fff,
        "dcr" => CameraFormat::Dcr,
        "dcs" => CameraFormat::Dcs,
        "raw" if crate::sniff::sniff(bytes) == crate::sniff::SniffedFormat::Rw2 => CameraFormat::Rw2,
        _ => return Err(EipError::UnsupportedRaw(name.to_owned())),
    })
}

/// Resolve the native sensor recipe without decoding pixels. Cache keys must
/// fingerprint the complete package, not only its RAW entry. Capture One assets
/// are not applied. Only ambiguous `.raw` members require managed inflation to
/// identify their backend; named backends need only the bounded ZIP inventory.
pub fn eip_file_sensor_recipe(
    request: &crate::DecodeRequest,
) -> Result<rrrah_core::MosaicRecipeManifest, EipError> {
    let budget = request
        .memory_budget
        .as_ref()
        .ok_or(EipError::Invalid("sensor import requires a memory budget"))?;
    let source = read_package_with_budget(request, budget)?;
    let manifest = inspect_eip(&source)?;
    let name = &manifest.entries[manifest.raw_index].name;
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    request.check_cancelled()?;
    match extension.as_str() {
        "cr3" => Ok(crate::NATIVE_EOS_R8_MOSAIC_CONTRACT_1),
        "dng" | "gpr" => Ok(crate::NATIVE_DNG_MOSAIC_CONTRACT_1),
        "mrw" => Ok(crate::RawDecoder::mosaic_recipe(
            &crate::NativeMrwDecoder,
            request,
        )?),
        "crw" => Ok(crate::RawDecoder::mosaic_recipe(
            &crate::NativeCrwDecoder,
            request,
        )?),
        "raw" => {
            let raw = extract_eip_sensor_raw(&source, request)?;
            Ok(eip_camera_format(name, &raw.bytes)?.recipe())
        }
        _ => Ok(eip_camera_format(name, &[])?.recipe()),
    }
}

/// Lists a classic single-disk ZIP package with exactly one RAW candidate.
/// ZIP64 directories, encryption, links, unsafe names and unsupported codecs are refused.
/// Entry metadata is bounded; payload CRCs are not verified until payload read.
pub fn inspect_eip(bytes: &[u8]) -> Result<EipManifest, EipError> {
    let invalid = EipError::Invalid;
    // Admission before ZipArchive allocates from attacker-controlled directory counts.
    let start = bytes.len().saturating_sub(22 + 65535);
    let end = bytes
        .len()
        .checked_sub(22)
        .ok_or(invalid("missing ZIP directory"))?;
    let footer = (start..=end)
        .rev()
        .find(|&p| {
            bytes[p..p + 4] == *b"PK\x05\x06"
                && p + 22 + usize::from(u16::from_le_bytes([bytes[p + 20], bytes[p + 21]])) == bytes.len()
        })
        .ok_or(invalid("missing ZIP directory"))?;
    let u16_at = |p| usize::from(u16::from_le_bytes([bytes[p], bytes[p + 1]]));
    let u32_at = |p| u32::from_le_bytes(bytes[p..p + 4].try_into().unwrap());
    let count = u16_at(footer + 10);
    if u16_at(footer + 4) != 0
        || u16_at(footer + 6) != 0
        || u16_at(footer + 8) != count
        || count == 0
        || count > MAX_ENTRIES
    {
        return Err(invalid("unsupported disk or entry count"));
    }
    let directory_bytes = usize::try_from(u32_at(footer + 12)).map_err(|_| invalid("directory overflow"))?;
    let directory_start = usize::try_from(u32_at(footer + 16)).map_err(|_| invalid("directory overflow"))?;
    if directory_bytes > MAX_DIRECTORY_BYTES || directory_start.checked_add(directory_bytes) != Some(footer) {
        return Err(invalid("unsupported directory extent or ZIP64"));
    }
    if bytes[footer + 22..]
        .windows(4)
        .any(|window| window == b"PK\x05\x06")
    {
        return Err(invalid("trailing ZIP end-of-central-directory signature"));
    }
    if footer
        .checked_sub(20)
        .is_some_and(|at| &bytes[at..at + 4] == b"PK\x06\x07")
    {
        return Err(invalid("unsupported ZIP64 locator"));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    if archive.central_directory_start() != directory_start as u64
        || archive.offset() != 0
        || archive.raw_zip64_extensible_data_sector().is_some()
    {
        return Err(invalid("unsupported directory offset or ZIP64"));
    }
    if archive.len() != count {
        return Err(invalid("directory count mismatch"));
    }
    let mut names = HashSet::new();
    let mut entries = Vec::with_capacity(count);
    let mut raw_index = None;
    let mut total = 0_u64;
    for i in 0..count {
        let entry = archive.by_index_raw(i)?;
        let name = std::str::from_utf8(entry.name_raw()).map_err(|_| invalid("non-UTF8 entry name"))?;
        if name.is_empty()
            || name.len() > 256
            || name.contains(['\\', ':', '\0'])
            || name.starts_with('/')
            || name.split('/').any(|part| part == ".." || part == ".")
        {
            return Err(invalid("unsafe entry name"));
        }
        if !names.insert(name.to_owned()) {
            return Err(invalid("duplicate entry name"));
        }
        if entry.encrypted()
            || entry.is_symlink()
            || !matches!(
                entry.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            )
        {
            return Err(invalid("unsupported entry storage"));
        }
        total = total
            .checked_add(entry.size())
            .filter(|n| *n <= MAX_EXPANDED_BYTES)
            .ok_or(invalid("expanded package limit"))?;
        let extension = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
        if !entry.is_dir()
            && extension.as_deref().is_some_and(|ext| {
                matches!(
                    ext,
                    "iiq"
                        | "raw"
                        | "dng"
                        | "cr2"
                        | "cr3"
                        | "nef"
                        | "nrw"
                        | "arw"
                        | "sr2"
                        | "srf"
                        | "orf"
                        | "raf"
                        | "pef"
                        | "ptx"
                        | "rw2"
                        | "rwl"
                        | "mrw"
                        | "erf"
                        | "kdc"
                        | "srw"
                        | "3fr"
                        | "fff"
                        | "dcr"
                        | "dcs"
                        | "mos"
                        | "mef"
                        | "crw"
                        | "x3f"
                        | "gpr"
                        | "bay"
                        | "cap"
                        | "rwz"
                )
            })
        {
            if entry.size() == 0 || raw_index.replace(entries.len()).is_some() {
                return Err(invalid("empty or ambiguous RAW source"));
            }
        }
        entries.push(EipEntry {
            name: name.to_owned(),
            bytes: entry.size(),
            compressed_bytes: entry.compressed_size(),
        });
    }
    Ok(EipManifest {
        entries,
        raw_index: raw_index.ok_or(invalid("missing RAW source"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn package(names: &[&str], compression: zip::CompressionMethod) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in names {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default().compression_method(compression),
                )
                .unwrap();
            writer.write_all(b"payload").unwrap();
        }
        writer.finish().unwrap().into_inner()
    }
    #[test]
    #[ignore = "manual real CR3 file lifecycle qualification"]
    fn file_cr3_sensor_matches_original_with_package_raw_and_sensor_admission() {
        use crate::RawDecoder;
        let original = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let reference_root = rrrah_core::MemoryBudget::new(128 * 1024 * 1024);
        let mut original_request = crate::DecodeRequest::new(&original);
        original_request.memory_budget = Some(reference_root.clone());
        let reference = crate::NativeRawDecoder.decode(&original_request).unwrap().mosaic;
        let raw_bytes = std::fs::metadata(&original).unwrap().len();
        let dir = std::env::temp_dir().join(format!(
            "rrrah-eip-positive-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let path = dir.join(format!("{compression:?}.eip"));
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            writer
                .start_file(
                    "source.CR3",
                    zip::write::SimpleFileOptions::default().compression_method(compression),
                )
                .unwrap();
            std::io::copy(&mut std::fs::File::open(&original).unwrap(), &mut writer).unwrap();
            writer.finish().unwrap();
            let package_bytes = std::fs::metadata(&path).unwrap().len();
            let root = rrrah_core::MemoryBudget::new(256 * 1024 * 1024);
            let mut request = crate::DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            assert_eq!(
                crate::NativeRawDecoder.mosaic_recipe(&request).unwrap(),
                crate::NATIVE_EOS_R8_MOSAIC_CONTRACT_1
            );
            let common = crate::NativeRawDecoder.decode(&request).unwrap();
            assert_eq!(common.mosaic.metadata, reference.metadata);
            assert_eq!(common.mosaic.pixels, reference.pixels);
            drop(common);
            assert_eq!(root.used(), 0);
            let imported = decode_eip_file_sensor(&request).unwrap();
            assert_eq!(imported.decoded.mosaic.metadata, reference.metadata);
            assert_eq!(imported.decoded.mosaic.pixels, reference.pixels);
            let sensor_bytes = imported.decoded.mosaic.pixels.capacity_bytes();
            assert_eq!(root.used(), sensor_bytes);
            let peak = root.peak();
            assert!(peak >= (package_bytes + raw_bytes).max(raw_bytes + sensor_bytes));
            // Model the former file lifecycle: retain the managed ZIP through decoding.
            let retained_root = rrrah_core::MemoryBudget::new(256 * 1024 * 1024);
            let mut retained_request = request.clone();
            retained_request.memory_budget = Some(retained_root.clone());
            let retained_source = read_package_with_budget(&retained_request, &retained_root).unwrap();
            let retained = decode_eip_sensor(&retained_source, &retained_request).unwrap();
            assert_eq!(retained.decoded.mosaic.pixels, reference.pixels);
            assert_eq!(retained.decoded.mosaic.metadata, reference.metadata);
            assert_eq!(retained_root.peak(), peak + package_bytes);
            drop(retained);
            drop(retained_source);
            assert_eq!(retained_root.used(), 0);
            let clone = imported.decoded.mosaic.pixels.clone();
            drop(imported);
            assert_eq!(root.used(), sensor_bytes);
            drop(clone);
            assert_eq!(root.used(), 0);
            let tight = rrrah_core::MemoryBudget::new(peak - 1);
            request.memory_budget = Some(tight.clone());
            assert!(decode_eip_file_sensor(&request).is_err());
            assert_eq!(tight.used(), 0);
            let exact = rrrah_core::MemoryBudget::new(peak);
            request.memory_budget = Some(exact.clone());
            let retry = decode_eip_file_sensor(&request).unwrap();
            assert_eq!(retry.decoded.mosaic.pixels, reference.pixels);
            drop(retry);
            assert_eq!(exact.used(), 0);
            eprintln!(
                "EIP file {compression:?}: package={package_bytes} raw={raw_bytes} sensor={sensor_bytes} peak={peak} samples={} final=0",
                reference.pixels.len()
            );
        }
        drop(reference);
        assert_eq!(reference_root.used(), 0);
    }
    #[test]
    #[ignore = "requires pinned official HERO9 GPR source"]
    fn common_eip_gpr_preserves_original_sensor_and_development_metadata() {
        let source_path =
            std::path::PathBuf::from(std::env::var("RRRAH_GPR_CORPUS").unwrap()).join("HERO9.GPR");
        common_eip_sensor_matches_original(source_path, "source.GPR");
    }

    #[test]
    #[ignore = "requires pinned EOS 10D CRW source"]
    fn common_eip_crw_preserves_original_sensor_and_metadata() {
        common_eip_sensor_matches_original(
            std::path::PathBuf::from(std::env::var("RRRAH_CRW_SOURCE").unwrap()),
            "source.CRW",
        );
    }

    fn common_eip_sensor_matches_original(source_path: std::path::PathBuf, member: &str) {
        use crate::RawDecoder;
        let source = std::fs::read(&source_path).unwrap();
        let reference_root = rrrah_core::MemoryBudget::new(512 * 1024 * 1024);
        let mut reference_request = crate::DecodeRequest::new(&source_path);
        reference_request.memory_budget = Some(reference_root.clone());
        let reference = crate::NativeRawDecoder.decode(&reference_request).unwrap().mosaic;
        let path = std::env::temp_dir().join(format!(
            "rrrah-eip-gpr-{}-{}.eip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            writer
                .start_file(
                    member,
                    zip::write::SimpleFileOptions::default().compression_method(compression),
                )
                .unwrap();
            writer.write_all(&source).unwrap();
            writer.finish().unwrap();
            let root = rrrah_core::MemoryBudget::new(512 * 1024 * 1024);
            let mut request = crate::DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            assert_eq!(
                crate::NativeRawDecoder.mosaic_recipe(&request).unwrap(),
                crate::NativeRawDecoder.mosaic_recipe(&reference_request).unwrap()
            );
            let imported = crate::NativeRawDecoder.decode(&request).unwrap();
            assert_eq!(imported.mosaic.metadata, reference.metadata);
            assert_eq!(imported.mosaic.pixels, reference.pixels);
            let weight = imported.mosaic.pixels.capacity_bytes();
            assert_eq!(root.used(), weight);
            drop(imported);
            assert_eq!(root.used(), 0);
            eprintln!(
                "EIP {member} {compression:?}: {} samples and complete development metadata exact; peak={}; final=0",
                reference.pixels.len(),
                root.peak()
            );
        }
        drop(reference);
        assert_eq!(reference_root.used(), 0);
    }

    #[test]
    fn file_recipe_uses_inventory_without_inflating_named_raw() {
        let path = std::env::temp_dir().join(format!(
            "rrrah-eip-recipe-{}-{}.eip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        for ext in [
            "crw", "cr3", "dng", "gpr", "mrw", "iiq", "mos", "pef", "ptx", "nef", "rw2", "sr2",
        ] {
            for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
                let bytes = package(
                    &[&format!("source.{ext}"), "CaptureOne/settings.cos"],
                    compression,
                );
                std::fs::write(&path, &bytes).unwrap();
                let root = rrrah_core::MemoryBudget::new(bytes.len() as u64);
                let mut request = crate::DecodeRequest::new(&path);
                request.memory_budget = Some(root.clone());
                let actual = eip_file_sensor_recipe(&request).unwrap();
                let inner = crate::DecodeRequest::new(format!("/nonexistent/source.{ext}"));
                let expected = crate::RawDecoder::mosaic_recipe(&crate::NativeRawDecoder, &inner).unwrap();
                assert_eq!(actual, expected, "{ext} {compression:?}");
                assert_eq!(root.peak(), bytes.len() as u64);
                assert_eq!(root.used(), 0);
                request.image_index = 1;
                let empty = rrrah_core::MemoryBudget::new(0);
                request.memory_budget = Some(empty.clone());
                assert!(matches!(
                    eip_file_sensor_recipe(&request),
                    Err(EipError::Decode(crate::DecodeError::UnsupportedImageIndex {
                        index: 1
                    }))
                ));
                assert_eq!(empty.peak(), 0);
            }
        }
    }

    #[test]
    fn common_eip_route_refuses_corruption_and_releases_managed_credit() {
        use crate::RawDecoder;
        let path = std::env::temp_dir().join(format!(
            "rrrah-eip-refusal-{}-{}.EIP",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let mut corrupt_crc = package(&["source.pef"], zip::CompressionMethod::Stored);
        let payload = corrupt_crc
            .windows(7)
            .position(|bytes| bytes == b"payload")
            .unwrap();
        corrupt_crc[payload] ^= 1;
        let cases = [
            b"not a ZIP".to_vec(),
            package(&["preview.png", "settings.cos"], zip::CompressionMethod::Stored),
            package(&["source.cap"], zip::CompressionMethod::Stored),
            package(&["first.pef", "second.dng"], zip::CompressionMethod::Stored),
            package(&["source.pef", "preview.png"], zip::CompressionMethod::Deflated),
            corrupt_crc,
        ];
        for bytes in cases {
            std::fs::write(&path, &bytes).unwrap();
            let root = rrrah_core::MemoryBudget::new(4096);
            let mut request = crate::DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            assert!(matches!(
                crate::NativeRawDecoder.decode(&request),
                Err(crate::DecodeError::NativeCamera { .. })
            ));
            assert_eq!(root.used(), 0);
            let empty = rrrah_core::MemoryBudget::new(0);
            request.memory_budget = Some(empty.clone());
            assert!(matches!(
                crate::NativeRawDecoder.decode(&request),
                Err(crate::DecodeError::Memory(_))
            ));
            assert_eq!(empty.used(), 0);
            assert_eq!(empty.peak(), 0);
        }
    }

    #[test]
    fn disk_package_and_inflated_raw_share_root_and_failures_release_source() {
        let path = std::env::temp_dir().join(format!(
            "rrrah-eip-bounded-{}-{}.eip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let bytes = package(&["source.pef", "CaptureOne/settings.cos"], compression);
            std::fs::write(&path, &bytes).unwrap();
            let mut request = crate::DecodeRequest::new(&path);
            let required = bytes.len() as u64 + 7;
            let root = rrrah_core::MemoryBudget::new(required);
            let raw = read_eip_raw_with_budget(&request, &root).unwrap();
            assert_eq!(&*raw.bytes, b"payload");
            assert_eq!(root.peak(), required);
            assert_eq!(root.used(), 7);
            let clone = raw.bytes.clone();
            drop(raw);
            assert_eq!(root.used(), 7);
            drop(clone);
            assert_eq!(root.used(), 0);
            let tight = rrrah_core::MemoryBudget::new(required - 1);
            assert!(matches!(
                read_eip_raw_with_budget(&request, &tight),
                Err(EipError::Memory(_))
            ));
            assert_eq!(tight.peak(), bytes.len() as u64);
            assert_eq!(tight.used(), 0);
            let fresh = rrrah_core::MemoryBudget::new(required);
            request.image_index = 1;
            assert!(matches!(
                read_eip_raw_with_budget(&request, &fresh),
                Err(EipError::Decode(crate::DecodeError::UnsupportedImageIndex {
                    index: 1
                }))
            ));
            assert_eq!(fresh.peak(), 0);
            request.image_index = 0;
            request.cancellation = Some(crate::GenerationToken::new(
                std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
                0,
            ));
            assert!(matches!(
                read_eip_raw_with_budget(&request, &fresh),
                Err(EipError::Decode(crate::DecodeError::Cancelled))
            ));
            assert_eq!(fresh.peak(), 0);
            request.cancellation = None;
            request.memory_budget = Some(fresh.clone());
            assert!(matches!(
                decode_eip_file_sensor(&request),
                Err(EipError::Decode(_))
            ));
            assert_eq!(fresh.used(), 0);
        }
    }
    #[test]
    fn inventories_raw_and_assets_without_inflating() {
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let b = package(
                &[
                    "0.IIQ",
                    "CaptureOne/Settings/settings.cos",
                    "Profiles/camera.icc",
                    "Profiles/lens.lcc",
                ],
                compression,
            );
            let m = inspect_eip(&b).unwrap();
            assert_eq!(m.raw_index, 0);
            assert_eq!(m.entries.len(), 4);
            assert!(m.entries.iter().all(|e| e.bytes == 7));
            // CRC damage does not change the structural inventory: payload verification is separate.
            let mut corrupted = b.clone();
            corrupted[35] ^= 1;
            assert!(inspect_eip(&corrupted).is_ok());
        }
    }
    #[test]
    fn ptx_member_is_inventory_raw_and_ambiguous_sources_are_refused() {
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let bytes = package(&["CaptureOne/settings.cos", "source.PTX"], compression);
            let manifest = inspect_eip(&bytes).unwrap();
            assert_eq!(manifest.raw_index, 1);
            let budget = rrrah_core::MemoryBudget::new(7);
            let raw = read_eip_raw(&bytes, &budget, &|| false).unwrap();
            assert_eq!(&*raw.bytes, b"payload");
            assert_eq!(budget.used(), 7);
            drop(raw);
            assert_eq!(budget.used(), 0);
            assert!(inspect_eip(&package(&["source.PTX", "other.pef"], compression)).is_err());
        }
    }
    #[test]
    fn ptx_and_pef_members_reach_native_decoder_and_release_failed_import() {
        for name in ["source.PTX", "source.pef"] {
            for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
                let bytes = package(&[name], compression);
                let mut request = crate::DecodeRequest::new("unread-package.eip");
                let budget = rrrah_core::MemoryBudget::new(7);
                request.memory_budget = Some(budget.clone());
                assert!(matches!(
                    decode_eip_sensor(&bytes, &request),
                    Err(EipError::Decode(_))
                ));
                assert_eq!(budget.peak(), 7);
                assert_eq!(budget.used(), 0);
                let zero = rrrah_core::MemoryBudget::new(0);
                request.memory_budget = Some(zero.clone());
                assert!(matches!(
                    decode_eip_sensor(&bytes, &request),
                    Err(EipError::Memory(_))
                ));
                assert_eq!(zero.peak(), 0);
            }
        }
    }
    #[test]
    fn rejects_unsafe_ambiguous_missing_and_duplicate_sources() {
        for names in [
            &["../0.iiq"][..],
            &["/0.iiq"],
            &["C:0.iiq"],
            &["0.iiq", "1.dng"],
            &["settings.cos"],
        ] {
            assert!(inspect_eip(&package(names, zip::CompressionMethod::Stored)).is_err());
        }
        let mut duplicate = package(&["0.iiq", "a.icc", "b.icc"], zip::CompressionMethod::Stored);
        for p in 0..duplicate.len() - 5 {
            if &duplicate[p..p + 5] == b"b.icc" {
                duplicate[p] = b'a';
            }
        }
        assert!(inspect_eip(&duplicate).is_err());
    }
    #[test]
    fn rejects_encryption_unknown_codec_and_expansion_claims() {
        let valid = package(&["0.iiq"], zip::CompressionMethod::Stored);
        let central = valid.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
        for (offset, value) in [(8, 1_u16), (10, 99_u16)] {
            let mut bad = valid.clone();
            bad[central + offset..central + offset + 2].copy_from_slice(&value.to_le_bytes());
            assert!(inspect_eip(&bad).is_err());
        }
        for size in [0_u32, 1024 * 1024 * 1024 + 1] {
            let mut bad = valid.clone();
            bad[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
            assert!(inspect_eip(&bad).is_err());
        }
        let huge_name = format!("{}.iiq", "a".repeat(256));
        assert!(inspect_eip(&package(&[&huge_name], zip::CompressionMethod::Stored)).is_err());
    }

    #[test]
    fn managed_raw_exact_bytes_crc_and_last_owner_accounting() {
        for compression in [zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated] {
            let package = package(&["0.iiq", "settings.cos"], compression);
            let budget = rrrah_core::MemoryBudget::new(7);
            let raw = read_eip_raw(&package, &budget, &|| false).unwrap();
            assert_eq!(&*raw.bytes, b"payload");
            assert_eq!(raw.manifest.entries[raw.manifest.raw_index].name, "0.iiq");
            let held = raw.bytes.clone();
            drop(raw);
            assert_eq!(budget.used(), 7);
            drop(held);
            assert_eq!(budget.used(), 0);
            let refused = rrrah_core::MemoryBudget::new(6);
            assert!(matches!(
                read_eip_raw(&package, &refused, &|| false),
                Err(EipError::Memory(_))
            ));
            assert_eq!(refused.peak(), 0);
            let mut corrupted = package.clone();
            let central = corrupted.windows(4).position(|b| b == b"PK\x01\x02").unwrap();
            // Corrupt CRC in both headers without corrupting DEFLATE data.
            corrupted[14] ^= 1;
            corrupted[central + 16] ^= 1;
            assert!(matches!(
                read_eip_raw(&corrupted, &budget, &|| false),
                Err(EipError::Io(_))
            ));
            assert_eq!(budget.used(), 0);
        }
    }
    #[test]
    fn cancellation_before_and_during_inflation_releases_admission() {
        use std::cell::Cell;
        let package = package(&["0.iiq"], zip::CompressionMethod::Deflated);
        let empty = rrrah_core::MemoryBudget::new(0);
        assert!(matches!(
            read_eip_raw(&[], &empty, &|| true),
            Err(EipError::Cancelled)
        ));
        assert_eq!(empty.peak(), 0);
        for stop in [2, 3, 4] {
            let calls = Cell::new(0);
            let budget = rrrah_core::MemoryBudget::new(7);
            let cancelled = || {
                calls.set(calls.get() + 1);
                calls.get() >= stop
            };
            assert!(matches!(
                read_eip_raw(&package, &budget, &cancelled),
                Err(EipError::Cancelled)
            ));
            assert_eq!(budget.used(), 0);
            assert_eq!(budget.peak(), if stop == 2 { 0 } else { 7 });
        }
    }
    #[test]
    #[ignore = "requires independently authored ZIP containing pinned IIQ source"]
    fn independent_zip_raw_matches_original_source() {
        let package = std::fs::read(std::env::var("RRRAH_EIP_PACKAGE").unwrap()).unwrap();
        let source = std::fs::read(std::env::var("RRRAH_EIP_RAW_SOURCE").unwrap()).unwrap();
        let budget = rrrah_core::MemoryBudget::new(source.len() as u64);
        let output = read_eip_raw(&package, &budget, &|| false).unwrap();
        assert_eq!(&*output.bytes, source.as_slice());
        assert_eq!(budget.used(), source.len() as u64);
        drop(output);
        assert_eq!(budget.used(), 0);
        // Cancel between chunks after some of the real large RAW has inflated.
        let calls = std::cell::Cell::new(0);
        let cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() >= 10
        };
        assert!(matches!(
            read_eip_raw(&package, &budget, &cancelled),
            Err(EipError::Cancelled)
        ));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "requires authored IIQ ZIP and independent corrected LibRaw sensor oracle"]
    fn memory_sensor_import_matches_full_independent_sensor() {
        let package = std::fs::read(std::env::var("RRRAH_EIP_PACKAGE").unwrap()).unwrap();
        let oracle = std::fs::read(std::env::var("RRRAH_EIP_SENSOR_ORACLE").unwrap()).unwrap();
        let budget = rrrah_core::MemoryBudget::new(96 * 1024 * 1024);
        // Deliberately nonexistent path proves import uses only supplied package bytes.
        let mut request = crate::DecodeRequest::new("/nonexistent/eip-sensor-import/source.eip");
        request.memory_budget = Some(budget.clone());
        let sensor = decode_eip_sensor(&package, &request).unwrap();
        assert_eq!(sensor.raw_recipe.decoder_backend_id(), 20);
        assert_eq!(sensor.manifest.entries.len(), 2);
        let mosaic = &sensor.decoded.mosaic;
        assert_eq!((mosaic.metadata.width, mosaic.metadata.height), (4134, 4128));
        assert!(mosaic.pixels.is_managed());
        assert_eq!(mosaic.pixels.len() * 2, oracle.len());
        assert!(
            mosaic
                .pixels
                .iter()
                .zip(oracle.chunks_exact(2))
                .all(|(a, b)| *a == u16::from_le_bytes([b[0], b[1]]))
        );
        assert_eq!(budget.used(), oracle.len() as u64);
        let held = mosaic.pixels.clone();
        drop(sensor);
        assert_eq!(budget.used(), oracle.len() as u64);
        drop(held);
        assert_eq!(budget.used(), 0);
        let small = rrrah_core::MemoryBudget::new(21495886);
        request.memory_budget = Some(small.clone());
        assert!(decode_eip_sensor(&package, &request).is_err());
        assert_eq!(small.used(), 0);
    }

    #[test]
    fn sensor_import_refuses_unsupported_raw_before_inflation_and_releases_bad_camera() {
        let zero = rrrah_core::MemoryBudget::new(0);
        let mut request = crate::DecodeRequest::new("not-read.eip");
        request.memory_budget = Some(zero.clone());
        let unsupported = package(&["0.mef"], zip::CompressionMethod::Deflated);
        assert!(matches!(
            decode_eip_sensor(&unsupported, &request),
            Err(EipError::UnsupportedRaw(_))
        ));
        assert_eq!(zero.peak(), 0);
        let budget = rrrah_core::MemoryBudget::new(7);
        request.memory_budget = Some(budget.clone());
        let malformed = package(&["0.iiq"], zip::CompressionMethod::Deflated);
        assert!(matches!(
            decode_eip_sensor(&malformed, &request),
            Err(EipError::Decode(_))
        ));
        assert_eq!(budget.peak(), 7);
        assert_eq!(budget.used(), 0);
        request.image_index = 1;
        assert!(matches!(
            decode_eip_sensor(&[], &request),
            Err(EipError::Decode(crate::DecodeError::UnsupportedImageIndex {
                index: 1
            }))
        ));
    }

    #[test]
    #[ignore = "requires authored DNG ZIP and independent LibRaw full sensor oracle"]
    fn memory_dng_import_matches_full_independent_sensor() {
        let package = std::fs::read(std::env::var("RRRAH_EIP_DNG_PACKAGE").unwrap()).unwrap();
        let oracle = std::fs::read(std::env::var("RRRAH_EIP_DNG_ORACLE").unwrap()).unwrap();
        let budget = rrrah_core::MemoryBudget::new(128 * 1024 * 1024);
        let mut request = crate::DecodeRequest::new("/nonexistent/eip-dng-import/source.eip");
        request.memory_budget = Some(budget.clone());
        let sensor = decode_eip_sensor(&package, &request).unwrap();
        assert_eq!(sensor.raw_recipe, crate::NATIVE_DNG_MOSAIC_CONTRACT_1);
        let mosaic = &sensor.decoded.mosaic;
        assert_eq!((mosaic.metadata.width, mosaic.metadata.height), (4352, 2868));
        assert_eq!(
            mosaic.metadata.cfa.as_ref().unwrap().cells,
            [
                rrrah_core::CfaColor::Blue,
                rrrah_core::CfaColor::Green,
                rrrah_core::CfaColor::Green,
                rrrah_core::CfaColor::Red
            ]
        );
        assert_eq!(
            mosaic.metadata.effective_crop(),
            rrrah_core::Rect::new(10, 10, 4288, 2848)
        );
        assert_eq!(mosaic.metadata.black_level.values, [1., 9., 9., 0.]);
        assert_eq!(mosaic.metadata.white_level.0, [4094.]);
        assert_eq!(mosaic.metadata.white_balance, [1.30078125 / 1.03125, 1., 3., 1.]);
        assert!(mosaic.pixels.is_managed());
        assert_eq!(mosaic.pixels.len() * 2, oracle.len());
        assert!(
            mosaic
                .pixels
                .iter()
                .zip(oracle.chunks_exact(2))
                .all(|(a, b)| *a == u16::from_le_bytes([b[0], b[1]]))
        );
        assert_eq!(budget.used(), oracle.len() as u64);
        let held = mosaic.pixels.clone();
        drop(sensor);
        assert_eq!(budget.used(), oracle.len() as u64);
        drop(held);
        assert_eq!(budget.used(), 0);
        let inventory = inspect_eip(&package).unwrap();
        let source_bytes = inventory.entries[inventory.raw_index].bytes;
        let small = rrrah_core::MemoryBudget::new(source_bytes);
        request.memory_budget = Some(small.clone());
        assert!(decode_eip_sensor(&package, &request).is_err());
        assert_eq!(small.used(), 0);
    }

    #[test]
    #[ignore = "requires authored local EOS R8 packages and independent sensor oracles"]
    fn memory_cr3_import_matches_both_independent_local_sensor_oracles() {
        let corpus = std::path::PathBuf::from(std::env::var("RRRAH_EIP_CR3_CORPUS").unwrap());
        let oracles = std::path::PathBuf::from(std::env::var("RRRAH_EIP_CR3_ORACLES").unwrap());
        for (id, wb) in [
            ("IMG_9043", [1678., 1024., 1659., 1024.]),
            ("IMG_9074", [1691., 1024., 1641., 1024.]),
        ] {
            let oracle = std::fs::read(oracles.join(format!("{id}.qualified-oracle.u16le"))).unwrap();
            for encoding in ["stored", "deflated"] {
                let package = std::fs::read(corpus.join(id).join(format!("cr3-{encoding}.eip"))).unwrap();
                let budget = rrrah_core::MemoryBudget::new(128 * 1024 * 1024);
                let mut request = crate::DecodeRequest::new("/nonexistent/eip-cr3-import/source.eip");
                request.memory_budget = Some(budget.clone());
                let sensor = decode_eip_sensor(&package, &request).unwrap();
                assert_eq!(sensor.raw_recipe, crate::NATIVE_EOS_R8_MOSAIC_CONTRACT_1);
                let mosaic = &sensor.decoded.mosaic;
                assert_eq!((mosaic.metadata.width, mosaic.metadata.height), (6188, 4120));
                assert_eq!(
                    mosaic.metadata.effective_crop(),
                    rrrah_core::Rect::new(168, 108, 6000, 4000)
                );
                assert_eq!(mosaic.metadata.black_level.values, [512.; 4]);
                assert_eq!(mosaic.metadata.white_level.0, [16383.]);
                assert_eq!(mosaic.metadata.white_balance, wb.map(|value| value / 1024.));
                assert!(mosaic.pixels.is_managed());
                assert_eq!(mosaic.pixels.len() * 2, oracle.len());
                assert!(
                    mosaic
                        .pixels
                        .iter()
                        .zip(oracle.chunks_exact(2))
                        .all(|(a, b)| *a == u16::from_le_bytes([b[0], b[1]])),
                    "{id}/{encoding}"
                );
                let held = mosaic.pixels.clone();
                drop(sensor);
                assert_eq!(budget.used(), oracle.len() as u64);
                drop(held);
                assert_eq!(budget.used(), 0);
                let inventory = inspect_eip(&package).unwrap();
                let source_bytes = inventory.entries[inventory.raw_index].bytes;
                let small = rrrah_core::MemoryBudget::new(source_bytes);
                request.memory_budget = Some(small.clone());
                assert!(decode_eip_sensor(&package, &request).is_err());
                assert_eq!(small.used(), 0);
            }
        }
    }

    #[test]
    #[ignore = "requires authored MRW packages and independent LibRaw full sensor oracles"]
    fn memory_mrw_import_matches_both_independent_sensor_oracles() {
        let corpus = std::path::PathBuf::from(std::env::var("RRRAH_EIP_MRW_CORPUS").unwrap());
        let oracles = std::path::PathBuf::from(std::env::var("RRRAH_EIP_MRW_ORACLES").unwrap());
        for (id, width, height, white, wb) in [
            (1826, 3016, 2008, 4091., [435., 256., 435., 256.]),
            (4419, 3272, 2456, 3983., [513., 256., 368., 256.]),
        ] {
            let oracle = std::fs::read(oracles.join(format!("rrrah-eip-mrw-{id}-reference.u16le"))).unwrap();
            for encoding in ["stored", "deflated"] {
                let package =
                    std::fs::read(corpus.join(id.to_string()).join(format!("mrw-{encoding}.eip"))).unwrap();
                let budget = rrrah_core::MemoryBudget::new(64 * 1024 * 1024);
                let mut request = crate::DecodeRequest::new("/nonexistent/eip-mrw-import/source.eip");
                request.memory_budget = Some(budget.clone());
                let sensor = decode_eip_sensor(&package, &request).unwrap();
                assert_eq!(sensor.raw_recipe.decoder_backend_id(), 12);
                let mosaic = &sensor.decoded.mosaic;
                assert_eq!((mosaic.metadata.width, mosaic.metadata.height), (width, height));
                assert_eq!(
                    mosaic.metadata.effective_crop(),
                    rrrah_core::Rect::new(0, 0, width, height)
                );
                assert_eq!(mosaic.metadata.black_level.values, [0.]);
                assert_eq!(mosaic.metadata.white_level.0, [white]);
                assert_eq!(mosaic.metadata.white_balance, wb.map(|v| v / 256.));
                assert!(mosaic.pixels.is_managed());
                assert_eq!(mosaic.pixels.len() * 2, oracle.len());
                assert!(
                    mosaic
                        .pixels
                        .iter()
                        .zip(oracle.chunks_exact(2))
                        .all(|(a, b)| *a == u16::from_le_bytes([b[0], b[1]])),
                    "{id}/{encoding}"
                );
                let held = mosaic.pixels.clone();
                drop(sensor);
                assert_eq!(budget.used(), oracle.len() as u64);
                drop(held);
                assert_eq!(budget.used(), 0);
                let inventory = inspect_eip(&package).unwrap();
                let small = rrrah_core::MemoryBudget::new(inventory.entries[inventory.raw_index].bytes);
                request.memory_budget = Some(small.clone());
                assert!(decode_eip_sensor(&package, &request).is_err());
                assert_eq!(small.used(), 0);
            }
        }
    }

    #[test]
    fn directory_admission_precedes_zip_metadata_allocation() {
        let valid = package(&["0.iiq"], zip::CompressionMethod::Stored);
        for n in 0..valid.len() {
            assert!(inspect_eip(&valid[..n]).is_err());
        }
        for field in [4, 6, 8, 10, 12, 16] {
            let mut bad = valid.clone();
            let p = bad.len() - 22 + field;
            bad[p] = 0xff;
            bad[p + 1] = 0xff;
            assert!(inspect_eip(&bad).is_err());
        }
    }
}
