//! Out-of-process RAW decoder worker protocol, resource limits, and parent
//! supervision.
//!
//! Isolates untrusted RAW parsing/decoding in a dedicated child process
//! (`rrrah-raw-worker`) with cleared environment, private temporary stdio files
//! (preventing pipe deadlocks), OS resource limits (`RLIMIT_CORE=0`,
//! `RLIMIT_CPU`, `RLIMIT_NOFILE`, and `RLIMIT_AS` on Linux), process-group
//! `SIGKILL` on timeout/cancellation/error, and bounded output capture.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use rrrah_core::{DecodedMosaic, MemoryBudget, RawMetadata};

use crate::{
    AdaptTimings, DecodeError, DecodeOutput, DecodeRequest, DecodeTimings, NativeRawDecoder, RawDecoder,
    RawMetadataProbe,
};

const MAGIC: &[u8; 4] = b"RRRW";
const VERSION: u8 = 1;
const OP_PROBE: u8 = 1;
const OP_DECODE: u8 = 2;
const STATUS_OK: u8 = 0;
const STATUS_ERR: u8 = 1;
const MAX_PATH_BYTES: usize = 65_536;
const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const REQUEST_HEADER_BYTES: usize = 4 + 1 + 1 + 4 + 8 + 8 + 8 + 4;
const RESPONSE_HEADER_BYTES: usize = 4 + 1 + 1 + 4 + 8;

/// Process and resource limits enforced by [`SandboxedRawDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawWorkerPolicy {
    pub deadline: Duration,
    pub poll_interval: Duration,
    pub cpu_limit_secs: u64,
    pub memory_limit_bytes: u64,
    pub max_output_bytes: usize,
    pub max_stderr_bytes: usize,
    pub max_open_files: u64,
}

impl Default for RawWorkerPolicy {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(30),
            poll_interval: Duration::from_millis(5),
            cpu_limit_secs: 30,
            memory_limit_bytes: 512 * 1024 * 1024,
            max_output_bytes: 384 * 1024 * 1024,
            max_stderr_bytes: 64 * 1024,
            max_open_files: 64,
        }
    }
}

/// [`RawDecoder`] implementation that executes untrusted `probe` and `decode`
/// calls inside an isolated `rrrah-raw-worker` child process.
#[derive(Debug, Clone)]
pub struct SandboxedRawDecoder {
    worker_executable: PathBuf,
    policy: RawWorkerPolicy,
}

impl SandboxedRawDecoder {
    #[must_use]
    pub fn new(worker_executable: impl Into<PathBuf>, policy: RawWorkerPolicy) -> Self {
        Self {
            worker_executable: worker_executable.into(),
            policy,
        }
    }

    #[must_use]
    pub fn with_default_policy(worker_executable: impl Into<PathBuf>) -> Self {
        Self::new(worker_executable, RawWorkerPolicy::default())
    }

    #[must_use]
    pub fn worker_executable(&self) -> &Path {
        &self.worker_executable
    }

    #[must_use]
    pub const fn policy(&self) -> RawWorkerPolicy {
        self.policy
    }

    /// Probes RAW metadata in an isolated worker process without decoding pixels.
    pub fn probe(&self, request: &DecodeRequest) -> Result<RawMetadataProbe, DecodeError> {
        request.check_cancelled()?;
        if request.image_index != 0 {
            return Err(DecodeError::UnsupportedImageIndex {
                index: request.image_index,
            });
        }
        let started = Instant::now();
        let bytes = run_raw_worker(&self.worker_executable, self.policy, request, OP_PROBE)?;
        request.check_cancelled()?;
        let (metadata, pixel_count, _) = parse_response_frame(&bytes, OP_PROBE)?;
        Ok(RawMetadataProbe {
            metadata,
            sample_count: usize::try_from(pixel_count).map_err(|_| DecodeError::DimensionOverflow)?,
            parse_elapsed: started.elapsed(),
            adapt_elapsed: Duration::ZERO,
        })
    }
}

impl RawDecoder for SandboxedRawDecoder {
    fn mosaic_recipe(
        &self,
        request: &DecodeRequest,
    ) -> Result<rrrah_core::MosaicRecipeManifest, DecodeError> {
        NativeRawDecoder.mosaic_recipe(request)
    }

    fn decode(&self, request: &DecodeRequest) -> Result<DecodeOutput, DecodeError> {
        let total_started = Instant::now();
        request.check_cancelled()?;
        if request.image_index != 0 {
            return Err(DecodeError::UnsupportedImageIndex {
                index: request.image_index,
            });
        }
        let run_started = Instant::now();
        let bytes = run_raw_worker(&self.worker_executable, self.policy, request, OP_DECODE)?;
        let raw_decode = run_started.elapsed();
        request.check_cancelled()?;

        let (metadata, pixel_count, pixel_bytes) = parse_response_frame(&bytes, OP_DECODE)?;
        let expected_pixels = u64::from(metadata.width)
            .checked_mul(u64::from(metadata.height))
            .ok_or(DecodeError::DimensionOverflow)?;
        if pixel_count != expected_pixels {
            return Err(worker_error(format!(
                "worker returned pixel count {pixel_count}, expected {expected_pixels}"
            )));
        }
        let expected_bytes = expected_pixels
            .checked_mul(2)
            .ok_or(DecodeError::DimensionOverflow)?;
        if pixel_bytes.len() as u64 != expected_bytes {
            return Err(worker_error(format!(
                "worker returned {} pixel bytes, expected {expected_bytes}",
                pixel_bytes.len()
            )));
        }
        let sample_count = usize::try_from(expected_pixels).map_err(|_| DecodeError::DimensionOverflow)?;
        let reservation = request
            .memory_budget
            .as_ref()
            .map(|budget| budget.try_reserve(expected_bytes))
            .transpose()?;

        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(sample_count)
            .map_err(|_| DecodeError::InputAllocation {
                bytes: expected_bytes as usize,
            })?;
        for chunk in pixel_bytes.chunks_exact(2) {
            pixels.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }

        let adapt_started = Instant::now();
        let mosaic = match reservation {
            Some(reservation) => DecodedMosaic::new(metadata, reservation.try_adopt(pixels)?)?,
            None => DecodedMosaic::new(metadata, Arc::new(pixels))?,
        };
        let adapt_elapsed = adapt_started.elapsed();
        request.check_cancelled()?;

        Ok(DecodeOutput {
            mosaic,
            timings: DecodeTimings {
                source_open: Duration::ZERO,
                decoder_select: Duration::ZERO,
                raw_image: raw_decode,
                raw_decode,
                native: None,
                dng: None,
                adapt: AdaptTimings {
                    total: adapt_elapsed,
                    ..Default::default()
                },
                adapt_metadata: adapt_elapsed,
                total: total_started.elapsed(),
            },
        })
    }
}

/// Serves exactly one framed request from `input` and writes one framed
/// response to `output`. Intended as the body of `rrrah-raw-worker`.
pub fn serve_raw_worker_once(input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    let request = match read_request_frame(input) {
        Ok(req) => req,
        Err(err) => {
            write_error_frame(output, &err.to_string())?;
            output.flush()?;
            return Err(err);
        }
    };

    apply_worker_rlimits(
        request.cpu_limit_secs,
        request.memory_limit_bytes,
        request.max_open_files,
    );

    let mut decode_request = DecodeRequest::new(PathBuf::from(request.path));
    decode_request.image_index = request.image_index as usize;
    decode_request.memory_budget = Some(MemoryBudget::new(request.memory_limit_bytes));

    match request.op {
        OP_PROBE => match NativeRawDecoder.probe(&decode_request) {
            Ok(probe) => match serde_json::to_vec(&probe.metadata) {
                Ok(meta_json) => {
                    write_ok_frame(output, &meta_json, probe.sample_count as u64, &[])?;
                }
                Err(err) => write_error_frame(output, &format!("serialize metadata: {err}"))?,
            },
            Err(err) => write_error_frame(output, &err.to_string())?,
        },
        OP_DECODE => match NativeRawDecoder.decode(&decode_request) {
            Ok(decoded) => match serde_json::to_vec(&decoded.mosaic.metadata) {
                Ok(meta_json) => {
                    let pixel_count = decoded.mosaic.pixels.len() as u64;
                    let mut raw_bytes = Vec::new();
                    let byte_len = decoded.mosaic.pixels.len().saturating_mul(2);
                    if raw_bytes.try_reserve_exact(byte_len).is_err() {
                        write_error_frame(output, "worker failed to allocate response pixel buffer")?;
                    } else {
                        for &sample in decoded.mosaic.pixels.iter() {
                            raw_bytes.extend_from_slice(&sample.to_le_bytes());
                        }
                        write_ok_frame(output, &meta_json, pixel_count, &raw_bytes)?;
                    }
                }
                Err(err) => write_error_frame(output, &format!("serialize metadata: {err}"))?,
            },
            Err(err) => write_error_frame(output, &err.to_string())?,
        },
        other => write_error_frame(output, &format!("unsupported worker operation {other}"))?,
    }
    output.flush()
}

struct ParsedRequest {
    op: u8,
    image_index: u32,
    memory_limit_bytes: u64,
    cpu_limit_secs: u64,
    max_open_files: u64,
    path: String,
}

fn encode_request_frame(
    op: u8,
    request: &DecodeRequest,
    policy: RawWorkerPolicy,
) -> Result<Vec<u8>, DecodeError> {
    let path_str = request
        .path
        .to_str()
        .ok_or_else(|| worker_error("RAW path must be valid UTF-8 for worker protocol"))?;
    let path_bytes = path_str.as_bytes();
    if path_bytes.is_empty() || path_bytes.len() > MAX_PATH_BYTES {
        return Err(worker_error(format!(
            "RAW path length {} outside 1..={MAX_PATH_BYTES}",
            path_bytes.len()
        )));
    }
    let image_index = u32::try_from(request.image_index).map_err(|_| DecodeError::UnsupportedImageIndex {
        index: request.image_index,
    })?;
    let mut buf = Vec::with_capacity(REQUEST_HEADER_BYTES + path_bytes.len());
    buf.extend_from_slice(MAGIC);
    buf.push(VERSION);
    buf.push(op);
    buf.extend_from_slice(&image_index.to_le_bytes());
    buf.extend_from_slice(&policy.memory_limit_bytes.to_le_bytes());
    buf.extend_from_slice(&policy.cpu_limit_secs.to_le_bytes());
    buf.extend_from_slice(&policy.max_open_files.to_le_bytes());
    buf.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(path_bytes);
    Ok(buf)
}

fn read_request_frame(input: &mut impl Read) -> io::Result<ParsedRequest> {
    let mut header = [0_u8; REQUEST_HEADER_BYTES];
    input.read_exact(&mut header)?;
    if &header[0..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid RAW worker request magic",
        ));
    }
    if header[4] != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported RAW worker protocol version {}", header[4]),
        ));
    }
    let op = header[5];
    if op != OP_PROBE && op != OP_DECODE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid RAW worker op {op}"),
        ));
    }
    let image_index = u32::from_le_bytes(header[6..10].try_into().unwrap());
    let memory_limit_bytes = u64::from_le_bytes(header[10..18].try_into().unwrap());
    let cpu_limit_secs = u64::from_le_bytes(header[18..26].try_into().unwrap());
    let max_open_files = u64::from_le_bytes(header[26..34].try_into().unwrap());
    let path_len = u32::from_le_bytes(header[34..38].try_into().unwrap()) as usize;
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid RAW worker path length {path_len}"),
        ));
    }
    let mut path_bytes = vec![0_u8; path_len];
    input.read_exact(&mut path_bytes)?;
    let path = String::from_utf8(path_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "worker path is not UTF-8"))?;
    Ok(ParsedRequest {
        op,
        image_index,
        memory_limit_bytes,
        cpu_limit_secs,
        max_open_files,
        path,
    })
}

fn write_ok_frame(
    output: &mut impl Write,
    meta_json: &[u8],
    pixel_count: u64,
    pixel_bytes: &[u8],
) -> io::Result<()> {
    if meta_json.len() > MAX_PAYLOAD_BYTES {
        return write_error_frame(output, "metadata payload exceeds worker limit");
    }
    let mut header = [0_u8; RESPONSE_HEADER_BYTES];
    header[0..4].copy_from_slice(MAGIC);
    header[4] = VERSION;
    header[5] = STATUS_OK;
    header[6..10].copy_from_slice(&(meta_json.len() as u32).to_le_bytes());
    header[10..18].copy_from_slice(&pixel_count.to_le_bytes());
    output.write_all(&header)?;
    output.write_all(meta_json)?;
    if !pixel_bytes.is_empty() {
        output.write_all(pixel_bytes)?;
    }
    Ok(())
}

fn write_error_frame(output: &mut impl Write, message: &str) -> io::Result<()> {
    let bytes = message.as_bytes();
    let len = bytes.len().min(MAX_PAYLOAD_BYTES);
    let mut header = [0_u8; RESPONSE_HEADER_BYTES];
    header[0..4].copy_from_slice(MAGIC);
    header[4] = VERSION;
    header[5] = STATUS_ERR;
    header[6..10].copy_from_slice(&(len as u32).to_le_bytes());
    header[10..18].copy_from_slice(&0_u64.to_le_bytes());
    output.write_all(&header)?;
    output.write_all(&bytes[..len])
}

fn parse_response_frame(bytes: &[u8], expected_op: u8) -> Result<(RawMetadata, u64, &[u8]), DecodeError> {
    if bytes.len() < RESPONSE_HEADER_BYTES {
        return Err(worker_error("truncated RAW worker response header"));
    }
    if &bytes[0..4] != MAGIC {
        return Err(worker_error("invalid RAW worker response magic"));
    }
    if bytes[4] != VERSION {
        return Err(worker_error(format!(
            "unsupported RAW worker response version {}",
            bytes[4]
        )));
    }
    let status = bytes[5];
    let payload_len = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    let pixel_count = u64::from_le_bytes(bytes[10..18].try_into().unwrap());
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(worker_error("RAW worker response metadata exceeds limit"));
    }
    let payload_end = RESPONSE_HEADER_BYTES
        .checked_add(payload_len)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| worker_error("truncated RAW worker response payload"))?;
    let payload = &bytes[RESPONSE_HEADER_BYTES..payload_end];
    match status {
        STATUS_OK => {
            let metadata: RawMetadata = serde_json::from_slice(payload)
                .map_err(|err| worker_error(format!("invalid worker metadata JSON: {err}")))?;
            metadata
                .validate()
                .map_err(|err| worker_error(format!("invalid worker metadata: {err}")))?;
            let trailing = &bytes[payload_end..];
            if expected_op == OP_PROBE && !trailing.is_empty() {
                return Err(worker_error("unexpected pixel payload in worker probe response"));
            }
            Ok((metadata, pixel_count, trailing))
        }
        STATUS_ERR => {
            let message = String::from_utf8_lossy(payload).into_owned();
            Err(worker_error(message))
        }
        other => Err(worker_error(format!(
            "invalid RAW worker response status {other}"
        ))),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn apply_worker_rlimits(cpu_limit_secs: u64, memory_limit_bytes: u64, max_open_files: u64) {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    let clamp_rlimit = |resource: Resource, target: u64| {
        let existing = getrlimit(resource);
        let bounded = match existing.maximum {
            Some(max) => target.min(max),
            None => target,
        };
        let _ = setrlimit(
            resource,
            Rlimit {
                current: Some(bounded),
                maximum: existing.maximum.map(|max| max.min(bounded)).or(Some(bounded)),
            },
        );
    };

    let _ = setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    );
    clamp_rlimit(Resource::Cpu, cpu_limit_secs.max(1));
    clamp_rlimit(Resource::Nofile, max_open_files.max(16));

    #[cfg(target_os = "linux")]
    {
        let as_cap = memory_limit_bytes.saturating_mul(2).max(64 * 1024 * 1024);
        clamp_rlimit(Resource::As, as_cap);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = memory_limit_bytes;
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn apply_worker_rlimits(_cpu_limit_secs: u64, _memory_limit_bytes: u64, _max_open_files: u64) {}

struct OwnedChild {
    child: Child,
    reaped: bool,
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.terminate();
            let _ = self.child.wait();
        }
    }
}

impl OwnedChild {
    fn terminate(&mut self) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::process::{Pid, Signal, kill_process_group};
            let pid = i32::try_from(self.child.id())
                .ok()
                .and_then(Pid::from_raw)
                .filter(|p| p.as_raw_nonzero().get() > 1)
                .ok_or_else(|| io::Error::other("invalid RAW worker process group"))?;
            match kill_process_group(pid, Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
                #[cfg(target_os = "macos")]
                Err(rustix::io::Errno::PERM) => {
                    let _ = self.child.kill();
                    Ok(())
                }
                Err(err) => Err(err.into()),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = self.child.kill();
            Ok(())
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
            let pid = i32::try_from(self.child.id())
                .ok()
                .and_then(Pid::from_raw)
                .ok_or_else(|| io::Error::other("invalid RAW worker pid"))?;
            // Keep leader PID unreaped until its process group has been signalled.
            if waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            )?
            .is_none()
            {
                return Ok(None);
            }
            let _ = self.terminate();
            let status = self.child.wait()?;
            self.reaped = true;
            Ok(Some(status))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let status = self.child.try_wait()?;
            self.reaped = status.is_some();
            Ok(status)
        }
    }

    fn stop_and_reap(&mut self) {
        let _ = self.terminate();
        let _ = self.child.wait();
        self.reaped = true;
    }
}

fn capture_bounded(file: &mut File, limit: usize) -> Result<Vec<u8>, DecodeError> {
    let len_u64 = file
        .metadata()
        .map_err(|err| worker_error(err.to_string()))?
        .len();
    let len = usize::try_from(len_u64).map_err(|_| worker_error("worker output size overflow"))?;
    if len > limit {
        return Err(worker_error(format!(
            "worker output {len} bytes exceeds limit {limit}"
        )));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| DecodeError::InputAllocation { bytes: len })?;
    out.resize(len, 0);
    file.seek(SeekFrom::Start(0))
        .map_err(|err| worker_error(err.to_string()))?;
    file.read_exact(&mut out)
        .map_err(|err| worker_error(err.to_string()))?;
    Ok(out)
}

fn run_raw_worker(
    executable: &Path,
    policy: RawWorkerPolicy,
    request: &DecodeRequest,
    op: u8,
) -> Result<Vec<u8>, DecodeError> {
    if policy.deadline.is_zero()
        || policy.poll_interval.is_zero()
        || policy.poll_interval > policy.deadline
        || policy.max_output_bytes == 0
        || policy.max_stderr_bytes == 0
    {
        return Err(worker_error("invalid RAW worker policy"));
    }
    let deadline = Instant::now()
        .checked_add(policy.deadline)
        .ok_or_else(|| worker_error("RAW worker deadline overflow"))?;
    request.check_cancelled()?;

    let encoded = encode_request_frame(op, request, policy)?;
    let mut stdin_file = tempfile::tempfile().map_err(|err| worker_error(err.to_string()))?;
    stdin_file
        .write_all(&encoded)
        .map_err(|err| worker_error(err.to_string()))?;
    stdin_file
        .seek(SeekFrom::Start(0))
        .map_err(|err| worker_error(err.to_string()))?;
    let mut stdout_file = tempfile::tempfile().map_err(|err| worker_error(err.to_string()))?;
    let mut stderr_file = tempfile::tempfile().map_err(|err| worker_error(err.to_string()))?;

    let mut command = Command::new(executable);
    command.env_clear();
    command.stdin(Stdio::from(stdin_file));
    command.stdout(Stdio::from(
        stdout_file
            .try_clone()
            .map_err(|err| worker_error(err.to_string()))?,
    ));
    command.stderr(Stdio::from(
        stderr_file
            .try_clone()
            .map_err(|err| worker_error(err.to_string()))?,
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    request.check_cancelled()?;
    let mut child = OwnedChild {
        child: command
            .spawn()
            .map_err(|err| worker_error(format!("failed to spawn RAW worker: {err}")))?,
        reaped: false,
    };

    let status = loop {
        if request.check_cancelled().is_err() {
            child.stop_and_reap();
            return Err(DecodeError::Cancelled);
        }
        if Instant::now() >= deadline {
            child.stop_and_reap();
            return Err(worker_error("RAW worker timed out"));
        }
        let stdout_len = stdout_file
            .metadata()
            .map_err(|err| worker_error(err.to_string()))?
            .len();
        if stdout_len > policy.max_output_bytes as u64 {
            child.stop_and_reap();
            return Err(worker_error(format!(
                "RAW worker stdout {stdout_len} bytes exceeds limit {}",
                policy.max_output_bytes
            )));
        }
        let stderr_len = stderr_file
            .metadata()
            .map_err(|err| worker_error(err.to_string()))?
            .len();
        if stderr_len > policy.max_stderr_bytes as u64 {
            child.stop_and_reap();
            return Err(worker_error(format!(
                "RAW worker stderr {stderr_len} bytes exceeds limit {}",
                policy.max_stderr_bytes
            )));
        }
        if let Some(status) = child.try_wait().map_err(|err| worker_error(err.to_string()))? {
            break status;
        }
        std::thread::sleep(
            policy
                .poll_interval
                .min(deadline.saturating_duration_since(Instant::now())),
        );
    };

    request.check_cancelled()?;
    let stderr_bytes = capture_bounded(&mut stderr_file, policy.max_stderr_bytes)?;
    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let detail = stderr_text.trim();
        let message = if detail.is_empty() {
            format!("RAW worker exited with {status}")
        } else {
            format!("RAW worker exited with {status}: {detail}")
        };
        return Err(worker_error(message));
    }
    capture_bounded(&mut stdout_file, policy.max_output_bytes)
}

fn worker_error(message: impl Into<String>) -> DecodeError {
    DecodeError::NativeCamera {
        format: "RAW worker",
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::GenerationToken;

    #[test]
    fn worker_protocol_rejects_bad_magic_version_and_op() {
        let mut out = Vec::new();
        assert!(serve_raw_worker_once(&mut Cursor::new(b"BAD!"), &mut out).is_err());

        let mut bad_ver = [0_u8; REQUEST_HEADER_BYTES];
        bad_ver[0..4].copy_from_slice(MAGIC);
        bad_ver[4] = 99;
        bad_ver[5] = OP_PROBE;
        out.clear();
        assert!(serve_raw_worker_once(&mut Cursor::new(bad_ver), &mut out).is_err());

        let mut bad_op = bad_ver;
        bad_op[4] = VERSION;
        bad_op[5] = 7;
        out.clear();
        assert!(serve_raw_worker_once(&mut Cursor::new(bad_op), &mut out).is_err());
    }

    #[test]
    fn worker_cancels_and_rejects_nonzero_index_before_spawn() {
        let decoder = SandboxedRawDecoder::with_default_policy("/nonexistent/rrrah-raw-worker");
        let budget = MemoryBudget::new(0);
        let mut req = DecodeRequest::new("/nonexistent/file.dng");
        req.memory_budget = Some(budget.clone());
        req.image_index = 1;
        assert!(matches!(
            decoder.probe(&req),
            Err(DecodeError::UnsupportedImageIndex { index: 1 })
        ));
        assert!(matches!(
            decoder.decode(&req),
            Err(DecodeError::UnsupportedImageIndex { index: 1 })
        ));

        req.image_index = 0;
        req.cancellation = Some(GenerationToken::new(
            Arc::new(std::sync::atomic::AtomicU64::new(2)),
            1,
        ));
        assert!(matches!(decoder.probe(&req), Err(DecodeError::Cancelled)));
        assert!(matches!(decoder.decode(&req), Err(DecodeError::Cancelled)));
        assert_eq!(budget.peak(), 0);
    }
}
