//! Transactional, bounded-memory archive maintenance for the Vita launcher.
use crate::{Archive, Key};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const PART_SIZE: u64 = 1024 * 1024 * 1024;
pub const SPLIT_THRESHOLD: u64 = 2 * PART_SIZE;
pub const RESERVE: u64 = 16 * 1024 * 1024;
const BLOCK: usize = 256 * 1024;

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}
pub fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}
pub fn require_space(free: u64, bytes: u64) -> io::Result<()> {
    let need = bytes
        .checked_add(RESERVE)
        .ok_or_else(|| invalid("容量溢出"))?;
    if free < need {
        return Err(invalid(format!(
            "空间不足：需要 {} MiB，可用 {} MiB",
            need.div_ceil(1024 * 1024),
            free / 1024 / 1024
        )));
    }
    Ok(())
}

/// Own only files created by this operation; interrupted jobs never publish a
/// manifest. Leftovers after a power loss are refused on the next run.
#[derive(Default)]
struct Created(Vec<PathBuf>);
impl Created {
    fn open(&mut self, path: &Path) -> io::Result<File> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        self.0.push(path.to_owned());
        Ok(file)
    }
}
impl Drop for Created {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn packs(root: &Path) -> io::Result<Vec<PathBuf>> {
    // One directory only: never walk back/bak or any other backups.
    let directory = if root.join("Packs").is_dir() {
        root.join("Packs")
    } else {
        root.join("packs")
    };
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("gpk"))
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

#[derive(Clone, Debug)]
pub struct SplitFile {
    pub path: PathBuf,
    pub len: u64,
}
#[derive(Debug)]
pub struct SplitPlan {
    pub files: Vec<SplitFile>,
    pub bytes: u64,
    pub skipped: usize,
}

fn refuse_sidecars(path: &Path) -> io::Result<()> {
    let prefix =
        format!("{}.part", path.file_name().unwrap().to_string_lossy()).to_ascii_lowercase();
    for item in fs::read_dir(path.parent().unwrap())? {
        let item = item?;
        if item
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(&prefix)
        {
            return Err(invalid(format!(
                "已有分片或未完成任务，请先检查：{}",
                path.display()
            )));
        }
    }
    Ok(())
}
pub fn plan_split(root: &Path, mut progress: impl FnMut(String)) -> io::Result<SplitPlan> {
    let mut plan = SplitPlan {
        files: Vec::new(),
        bytes: 0,
        skipped: 0,
    };
    for path in packs(root)? {
        let len = crate::file_length(&path)?;
        if len <= SPLIT_THRESHOLD {
            continue;
        }
        if sidecar(&path, ".parts").exists() {
            progress(format!(
                "校验已有分片：{}",
                path.file_name().unwrap().to_string_lossy()
            ));
            verify_parts(&SplitFile { path, len }, PART_SIZE, &mut progress)?;
            plan.skipped += 1;
            continue;
        }
        refuse_sidecars(&path)?;
        plan.bytes = plan
            .bytes
            .checked_add(len)
            .ok_or_else(|| invalid("容量溢出"))?;
        plan.files.push(SplitFile { path, len });
    }
    Ok(plan)
}
fn count(len: u64, size: u64) -> io::Result<u64> {
    if len == 0 || size == 0 {
        return Err(invalid("文件长度或分片大小无效"));
    }
    Ok(len.div_ceil(size))
}
fn copy_exact(
    src: &mut File,
    dst: &mut File,
    bytes: u64,
    mut progress: impl FnMut(u64),
) -> io::Result<()> {
    let mut block = vec![0; BLOCK];
    let mut done = 0;
    while done < bytes {
        let take = (bytes - done).min(BLOCK as u64) as usize;
        src.read_exact(&mut block[..take])?;
        dst.write_all(&block[..take])?;
        done += take as u64;
        progress(done);
    }
    dst.sync_all()
}
fn verify_data(item: &SplitFile, size: u64, progress: &mut impl FnMut(String)) -> io::Result<()> {
    if crate::file_length(&item.path)? != item.len {
        return Err(invalid("原文件大小已改变"));
    }
    let mut src = File::open(&item.path)?;
    let mut a = vec![0; BLOCK];
    let mut b = vec![0; BLOCK];
    let mut done = 0;
    for index in 0..count(item.len, size)? {
        let part_path = sidecar(&item.path, &format!(".part{index:03}"));
        let mut part = File::open(&part_path)?;
        let length = size.min(item.len - index * size);
        if crate::file_length(&part_path)? != length {
            return Err(invalid("分片大小校验失败"));
        }
        let mut remaining = length;
        while remaining > 0 {
            let n = remaining.min(BLOCK as u64) as usize;
            src.read_exact(&mut a[..n])?;
            part.read_exact(&mut b[..n])?;
            if a[..n] != b[..n] {
                return Err(invalid("分片内容校验失败，原文件已保留"));
            }
            remaining -= n as u64;
            done += n as u64;
            progress(format!(
                "校验 {}：{}%",
                item.path.file_name().unwrap().to_string_lossy(),
                done * 100 / item.len
            ));
        }
    }
    Ok(())
}
pub fn verify_parts(
    item: &SplitFile,
    size: u64,
    progress: &mut impl FnMut(String),
) -> io::Result<()> {
    let expected = format!("{} {} {}", count(item.len, size)?, size, item.len);
    if fs::read_to_string(sidecar(&item.path, ".parts"))?.trim() != expected {
        return Err(invalid("分片清单校验失败"));
    }
    verify_data(item, size, progress)
}
/// Publish the manifest only after every byte has been read back and compared.
fn split_one(item: &SplitFile, size: u64, progress: &mut impl FnMut(String)) -> io::Result<()> {
    refuse_sidecars(&item.path)?;
    if crate::file_length(&item.path)? != item.len {
        return Err(invalid("原文件大小已改变"));
    }
    let mut created = Created::default();
    let mut src = File::open(&item.path)?;
    for index in 0..count(item.len, size)? {
        let mut dst = created.open(&sidecar(&item.path, &format!(".part{index:03}")))?;
        copy_exact(
            &mut src,
            &mut dst,
            size.min(item.len - index * size),
            |done| {
                progress(format!(
                    "拆分 {}：{}%",
                    item.path.file_name().unwrap().to_string_lossy(),
                    (index * size + done) * 100 / item.len
                ));
            },
        )?;
    }
    verify_data(item, size, progress)?;
    let manifest = sidecar(&item.path, ".parts");
    let temporary = sidecar(&item.path, ".parts.tmp");
    let mut out = created.open(&temporary)?;
    writeln!(out, "{} {} {}", count(item.len, size)?, size, item.len)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&temporary, &manifest)?;
    created.0.clear();
    Ok(())
}
pub fn split(
    plan: &SplitPlan,
    mut free: impl FnMut() -> io::Result<u64>,
    mut progress: impl FnMut(String),
) -> io::Result<Vec<SplitFile>> {
    if plan.files.is_empty() {
        return Ok(Vec::new());
    }
    require_space(free()?, plan.bytes)?;
    for item in &plan.files {
        require_space(free()?, item.len)?;
        split_one(item, PART_SIZE, &mut progress)?;
    }
    Ok(plan.files.clone())
}
/// Only called after explicit user confirmation; reverify immediately before
/// removing each source so a stale confirmation cannot delete an unverified file.
pub fn delete_originals(items: &[SplitFile], mut progress: impl FnMut(String)) -> io::Result<()> {
    for item in items {
        verify_parts(item, PART_SIZE, &mut progress)?;
        fs::remove_file(&item.path)?;
    }
    Ok(())
}

fn footer(file: &mut File, path: &Path, wrapper: Option<&[u8; 48]>) -> io::Result<(u64, u64)> {
    let len = crate::file_length(path)?;
    if len < 32 {
        return Err(invalid("文件过短，不是有效 GPK"));
    }
    file.seek(SeekFrom::Start(len - 32))?;
    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    if let Some(key) = wrapper {
        for (i, b) in bytes.iter_mut().enumerate() {
            *b ^= key[((len - 32 + i as u64) % 48) as usize];
        }
    }
    if &bytes[..12] != b"STKFile0PIDX" || &bytes[16..] != b"STKFile0PACKFILE" {
        return Err(invalid("GPK 文件校验失败，密钥不匹配或文件损坏"));
    }
    let index = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as u64;
    if index < 4 || index > len - 32 || index > 64 * 1024 * 1024 {
        return Err(invalid("GPK 索引长度无效"));
    }
    Ok((len, len - 32 - index))
}
fn check_index_size(
    file: &mut File,
    start: u64,
    key: &Key,
    wrapper: Option<&[u8; 48]>,
) -> io::Result<()> {
    file.seek(SeekFrom::Start(start))?;
    let mut size = [0; 4];
    file.read_exact(&mut size)?;
    if let Some(wrapper) = wrapper {
        for (i, byte) in size.iter_mut().enumerate() {
            *byte ^= wrapper[((start + i as u64) % 48) as usize];
        }
    }
    key.decrypt(&mut size);
    let bytes = u32::from_le_bytes(size);
    if bytes == 0 || bytes > 64 * 1024 * 1024 {
        return Err(invalid("索引解压大小无效，停止校验"));
    }
    Ok(())
}
fn validate(archive: &Archive, payload_end: u64) -> io::Result<()> {
    if archive.entries().is_empty() {
        return Err(invalid("GPK 索引为空"));
    }
    // Cross Days Script.GPK contains short scripts, not whole movie streams.
    // Validate each decoded entry before accepting a key.
    for entry in archive.entries() {
        if entry.unpacked_size > 32 * 1024 * 1024 || entry.stored_len() > 32 * 1024 * 1024 {
            return Err(invalid("脚本条目过大，停止校验"));
        }
        if entry
            .offset
            .checked_add(entry.stored_len())
            .is_none_or(|end| end > payload_end)
        {
            return Err(invalid("脚本条目超出资源区，停止校验"));
        }
        archive.read(entry).map_err(invalid)?;
    }
    Ok(())
}
/// Read-only verification; generation is a separate operation that publishes
/// only a validated 48-byte sidecar, never a converted resource archive.
#[derive(Debug, PartialEq, Eq)]
pub enum PackkeyStatus {
    NotRequired,
    Valid,
}
pub fn check_packkey(root: &Path, key: &Key) -> io::Result<PackkeyStatus> {
    let path = packs(root)?
        .into_iter()
        .find(|p| p.file_name().unwrap().eq_ignore_ascii_case("Script.GPK"))
        .ok_or_else(|| invalid("未找到 Script.GPK"))?;
    let mut file = File::open(&path)?;
    if let Ok((_, start)) = footer(&mut file, &path, None) {
        check_index_size(&mut file, start, key, None)?;
        let archive = Archive::from_file(path, file, key).map_err(invalid)?;
        validate(&archive, start)?;
        return Ok(PackkeyStatus::NotRequired);
    }
    let raw = fs::read(root.join("CrossDays.packkey")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            invalid("缺少 CrossDays.packkey，请使用生成密钥功能")
        } else {
            error
        }
    })?;
    let wrapper: [u8; 48] = raw
        .try_into()
        .map_err(|_| invalid("CrossDays.packkey 必须是 48 字节"))?;
    validate_packkey(&path, key, wrapper)?;
    Ok(PackkeyStatus::Valid)
}
fn validate_packkey(path: &Path, key: &Key, wrapper: [u8; 48]) -> io::Result<()> {
    let mut input = File::open(path)?;
    let (_, start) = footer(&mut input, path, Some(&wrapper))?;
    check_index_size(&mut input, start, key, Some(&wrapper))?;
    let archive =
        Archive::from_file_wrapped(path.to_owned(), input, key, wrapper).map_err(invalid)?;
    validate(&archive, start)
}

/// Contains a candidate recovered from the player's DLL, not a bundled key.
/// Intentionally not Debug: do not print its bytes in logs.
pub struct PackkeyPlan {
    root: PathBuf,
    wrapper: [u8; 48],
}
fn script_path(root: &Path) -> io::Result<PathBuf> {
    packs(root)?
        .into_iter()
        .find(|p| p.file_name().unwrap().eq_ignore_ascii_case("Script.GPK"))
        .ok_or_else(|| invalid("未找到 Script.GPK"))
}
fn recover_packkey(root: &Path, key: &Key) -> io::Result<[u8; 48]> {
    let path = root.join("PackDecryptor.dll");
    let len = crate::file_length(&path)?;
    if len == 0 || len > 8 * 1024 * 1024 {
        return Err(invalid("PackDecryptor.dll 大小无效"));
    }
    let mut image = Vec::new();
    File::open(path)?
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut image)?;
    if image.len() as u64 != len {
        return Err(invalid("PackDecryptor.dll 已改变"));
    }
    let restored = crate::packdecryptor::restore_data(&image)?;
    extract_packkey(&restored, &script_path(root)?, key)
}
/// Existing files, including invalid keys, are never silently overwritten.
/// None means that the ordinary pack or existing key passed full validation.
pub fn plan_packkey(root: &Path, key: &Key) -> io::Result<Option<PackkeyPlan>> {
    let path = script_path(root)?;
    let mut file = File::open(&path)?;
    if footer(&mut file, &path, None).is_ok() || root.join("CrossDays.packkey").exists() {
        check_packkey(root, key)?;
        return Ok(None);
    }
    let wrapper = recover_packkey(root, key)?;
    Ok(Some(PackkeyPlan {
        root: root.to_owned(),
        wrapper,
    }))
}
pub fn generate_packkey(
    plan: &PackkeyPlan,
    key: &Key,
    free: u64,
    mut progress: impl FnMut(String),
) -> io::Result<()> {
    require_space(free, 48)?;
    let output = plan.root.join("CrossDays.packkey");
    if output.exists() {
        return Err(invalid("CrossDays.packkey 已存在，未覆盖"));
    }
    progress("正在重新还原 DLL 并校验全部脚本".into());
    let current = recover_packkey(&plan.root, key)?;
    if current != plan.wrapper {
        return Err(invalid("源文件已改变，请重新校验"));
    }
    let temporary = plan.root.join("CrossDays.packkey.tmp");
    let mut created = Created::default();
    let mut file = created.open(&temporary)?;
    file.write_all(&current)?;
    file.sync_all()?;
    drop(file);
    let bytes = fs::read(&temporary)?;
    if bytes.as_slice() != current {
        return Err(invalid("密钥回读校验失败"));
    }
    validate_packkey(&script_path(&plan.root)?, key, current)?;
    if output.exists() {
        return Err(invalid("CrossDays.packkey 已存在，未覆盖"));
    }
    fs::rename(&temporary, &output)?;
    created.0.clear();
    progress("CrossDays.packkey 已生成并校验，Script.GPK 保持原样".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "days-tools-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("Packs")).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn pack() -> (Vec<u8>, Key) {
        let key = Key::from_bytes([0x53; 16]);
        let payload = b"test script contents";
        let mut index = Vec::new();
        let name: Vec<u16> = "sample.ORS".encode_utf16().collect();
        index.extend_from_slice(&(name.len() as u16).to_le_bytes());
        for c in name {
            index.extend_from_slice(&c.to_le_bytes());
        }
        index.extend_from_slice(&[0; 6]);
        for value in [0u32, payload.len() as u32, 0, 0] {
            index.extend_from_slice(&value.to_le_bytes());
        }
        index.push(0);
        index.extend_from_slice(&[0, 0]);
        let zipped = miniz_oxide::deflate::compress_to_vec_zlib(&index, 6);
        let mut encrypted = (index.len() as u32).to_le_bytes().to_vec();
        encrypted.extend(zipped);
        key.decrypt(&mut encrypted);
        let mut bytes = payload.to_vec();
        bytes.extend_from_slice(&encrypted);
        bytes.extend_from_slice(b"STKFile0PIDX");
        bytes.extend_from_slice(&(encrypted.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"STKFile0PACKFILE");
        (bytes, key)
    }
    fn wrapped_pack(plain: &[u8], wrapper: &[u8; 48]) -> Vec<u8> {
        let index = u32::from_le_bytes(
            plain[plain.len() - 20..plain.len() - 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let start = plain.len() - 32 - index;
        let mut wrapped = plain.to_vec();
        for at in start..wrapped.len() {
            wrapped[at] ^= wrapper[at % 48];
        }
        wrapped
    }
    #[test]
    fn native_generation_needs_no_existing_key_and_never_rewrites_pack() {
        let temp = Temp::new();
        let (plain, key) = pack();
        let wrapper = std::array::from_fn::<_, 48, _>(|i| (i + 1) as u8);
        let wrapped = wrapped_pack(&plain, &wrapper);
        let path = temp.0.join("Packs/Script.GPK");
        fs::write(&path, &wrapped).unwrap();
        let mut data = [0; 512];
        data[28..76].copy_from_slice(&wrapper);
        let dll = crate::packdecryptor::tests::image(&data);
        fs::write(temp.0.join("PackDecryptor.dll"), &dll).unwrap();
        let plan = plan_packkey(&temp.0, &key).unwrap().unwrap();
        assert!(generate_packkey(&plan, &key, 0, |_| {}).is_err());
        assert!(!temp.0.join("CrossDays.packkey.tmp").exists());
        // A conflicting temporary file is preserved, rather than overwritten.
        fs::write(temp.0.join("CrossDays.packkey.tmp"), b"old job").unwrap();
        assert!(generate_packkey(&plan, &key, u64::MAX, |_| {}).is_err());
        assert_eq!(
            fs::read(temp.0.join("CrossDays.packkey.tmp")).unwrap(),
            b"old job"
        );
        fs::remove_file(temp.0.join("CrossDays.packkey.tmp")).unwrap();
        generate_packkey(&plan, &key, u64::MAX, |_| {}).unwrap();
        assert_eq!(fs::read(temp.0.join("CrossDays.packkey")).unwrap(), wrapper);
        assert_eq!(fs::read(&path).unwrap(), wrapped);
        assert!(plan_packkey(&temp.0, &key).unwrap().is_none());
        assert!(generate_packkey(&plan, &key, u64::MAX, |_| {}).is_err());
        fs::remove_file(temp.0.join("CrossDays.packkey")).unwrap();
        let mut broken = dll;
        broken[0xa8] ^= 1;
        fs::write(temp.0.join("PackDecryptor.dll"), broken).unwrap();
        assert!(generate_packkey(&plan, &key, u64::MAX, |_| {}).is_err());
        assert!(!temp.0.join("CrossDays.packkey").exists());
        assert!(!temp.0.join("CrossDays.packkey.tmp").exists());
        assert_eq!(fs::read(&path).unwrap(), wrapped);
    }
    #[test]
    fn key_check_validates_payload_without_rewriting_any_game_file() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/Script.GPK");
        let (plain, key) = pack();
        fs::write(&path, &plain).unwrap();
        assert_eq!(
            check_packkey(&temp.0, &key).unwrap(),
            PackkeyStatus::NotRequired
        );
        let wrapper = std::array::from_fn::<_, 48, _>(|i| (i + 1) as u8);
        let wrapped = wrapped_pack(&plain, &wrapper);
        fs::write(&path, &wrapped).unwrap();
        assert!(check_packkey(&temp.0, &key).is_err());
        fs::write(temp.0.join("CrossDays.packkey"), [1; 48]).unwrap();
        assert!(check_packkey(&temp.0, &key).is_err());
        fs::write(temp.0.join("CrossDays.packkey"), wrapper).unwrap();
        assert_eq!(check_packkey(&temp.0, &key).unwrap(), PackkeyStatus::Valid);
        assert_eq!(fs::read(&path).unwrap(), wrapped);
        assert_eq!(fs::read(temp.0.join("CrossDays.packkey")).unwrap(), wrapper);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
    #[test]
    fn candidate_extraction_rejects_footer_only_match_and_bad_index() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/Script.GPK");
        let (plain, key) = pack();
        let wrapper = std::array::from_fn::<_, 48, _>(|i| (i + 1) as u8);
        let wrapped = wrapped_pack(&plain, &wrapper);
        fs::write(&path, &wrapped).unwrap();
        let mut module = vec![0; 75];
        module.extend_from_slice(&wrapper);
        module.extend_from_slice(&[0; 100]);
        assert_eq!(extract_packkey(&module, &path, &key).unwrap(), wrapper);
        let mut false_candidate = module.clone();
        let at = ((wrapped.len() - 32 + 12) % 48) + 75;
        false_candidate[at] ^= 0x80;
        assert!(extract_packkey(&false_candidate, &path, &key).is_err());
        assert!(extract_packkey(&module, &path, &Key::from_bytes([0; 16])).is_err());
        assert_eq!(fs::read(&path).unwrap(), wrapped);
        assert!(!temp.0.join("CrossDays.packkey").exists());
    }
    #[test]
    fn split_round_trips_and_rejects_corruption_or_existing_outputs() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/test.GPK");
        let source: Vec<u8> = (0..113).collect();
        fs::write(&path, &source).unwrap();
        let item = SplitFile {
            path: path.clone(),
            len: source.len() as u64,
        };
        split_one(&item, 31, &mut |_| {}).unwrap();
        verify_parts(&item, 31, &mut |_| {}).unwrap();
        assert_eq!(fs::read(sidecar(&path, ".part003")).unwrap(), source[93..]);
        assert!(split_one(&item, 31, &mut |_| {}).is_err());
        fs::write(sidecar(&path, ".part001"), [5; 31]).unwrap();
        assert!(verify_parts(&item, 31, &mut |_| {}).is_err());
        assert_eq!(fs::read(&path).unwrap(), source);
    }
    #[test]
    fn published_parts_work_with_the_runtime_reader_without_the_original() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/Script.GPK");
        let (plain, key) = pack();
        fs::write(&path, &plain).unwrap();
        let item = SplitFile {
            path: path.clone(),
            len: plain.len() as u64,
        };
        split_one(&item, 29, &mut |_| {}).unwrap();
        verify_parts(&item, 29, &mut |_| {}).unwrap();
        fs::remove_file(&path).unwrap();
        let archive = Archive::open(&path, &key).unwrap();
        assert_eq!(
            archive.read(&archive.entries()[0]).unwrap(),
            b"test script contents"
        );
    }

    #[test]
    fn above_two_gib_length_and_space_estimate_stay_unsigned_64_bit() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/Movie04.GPK");
        let length = 2_288_952_807u64;
        File::create(&path).unwrap().set_len(length).unwrap();
        let plan = plan_split(&temp.0, |_| {}).unwrap();
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.bytes, length);
        assert_eq!(plan.files[0].len, length);
        assert!(require_space(3149 * 1024 * 1024, plan.bytes).is_ok());
        assert_eq!((plan.bytes + RESERVE).div_ceil(1024 * 1024), 2199);
        assert!(!sidecar(&path, ".part000").exists());
    }

    #[test]
    fn low_space_does_not_create_any_outputs() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/test.GPK");
        fs::write(&path, [1; 50]).unwrap();
        let plan = SplitPlan {
            files: vec![SplitFile {
                path: path.clone(),
                len: 50,
            }],
            bytes: 50,
            skipped: 0,
        };
        assert!(split(&plan, || Ok(49), |_| {}).is_err());
        assert!(!sidecar(&path, ".part000").exists());
        assert!(require_space(RESERVE + 49, 50).is_err());
        assert!(require_space(RESERVE + 50, 50).is_ok());
        assert!(require_space(u64::MAX, u64::MAX).is_err());
    }
    #[test]
    fn source_deletion_requires_valid_parts_and_preserves_source_on_error() {
        let temp = Temp::new();
        let path = temp.0.join("Packs/test.GPK");
        fs::write(&path, b"original").unwrap();
        let item = SplitFile {
            path: path.clone(),
            len: 8,
        };
        assert!(delete_originals(std::slice::from_ref(&item), |_| {}).is_err());
        assert!(path.exists());
        split_one(&item, PART_SIZE, &mut |_| {}).unwrap();
        delete_originals(&[item], |_| {}).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(sidecar(&path, ".part000")).unwrap(), b"original");
    }
    #[test]
    fn backup_directories_are_never_scanned() {
        let temp = Temp::new();
        fs::create_dir_all(temp.0.join("Packs/bak")).unwrap();
        fs::write(temp.0.join("Packs/bak/Script.GPK"), b"backup").unwrap();
        assert!(packs(&temp.0).unwrap().is_empty());
    }
}
/// Extract the wrapper key from a locally supplied module image. Candidates
/// must decode both the footer and every Script.GPK entry; never trust a
/// filename, fixed offset, bundled key, or footer match alone.
pub fn extract_packkey(module: &[u8], path: &Path, key: &Key) -> io::Result<[u8; 48]> {
    let length = crate::file_length(path)?;
    if length < 32 {
        return Err(invalid("Script.GPK 文件过短"));
    }
    let start = length - 32;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut tail = [0u8; 32];
    file.read_exact(&mut tail)?;
    let known = b"STKFile0PIDX\0\0\0\0STKFile0PACKFILE";
    let anchor = (start % 48) as usize;
    let expected = tail[0] ^ known[0];
    let mut result = None;
    for (found, &value) in module.iter().enumerate() {
        if value != expected || found < anchor {
            continue;
        }
        let at = found - anchor;
        let Some(bytes) = module.get(at..at + 48) else {
            continue;
        };
        let candidate: [u8; 48] = bytes.try_into().unwrap();
        if !(0..12)
            .chain(16..32)
            .all(|i| tail[i] ^ candidate[((start + i as u64) % 48) as usize] == known[i])
        {
            continue;
        }
        let mut input = File::open(path)?;
        let Ok((_, data_end)) = footer(&mut input, path, Some(&candidate)) else {
            continue;
        };
        if check_index_size(&mut input, data_end, key, Some(&candidate)).is_err() {
            continue;
        }
        let Ok(archive) = Archive::from_file_wrapped(path.to_owned(), input, key, candidate) else {
            continue;
        };
        if validate(&archive, data_end).is_err() {
            continue;
        }
        if result.is_some_and(|previous| previous != candidate) {
            return Err(invalid("发现多个有效密钥，停止生成"));
        }
        result = Some(candidate);
    }
    result.ok_or_else(|| invalid("模块中没有可校验的运行时密钥；受保护 DLL 尚需还原"))
}
