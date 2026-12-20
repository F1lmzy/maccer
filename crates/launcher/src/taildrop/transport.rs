//! Native Taildrop transport.
//!
//! Control operations (tailnet targets and incoming files) use Tailscale's
//! local API over its Unix socket. Sending goes straight to the target's
//! PeerAPI TCP endpoint (the same endpoint the Windows client uses), avoiding
//! the extra local API proxy hop and the CLI subprocess. When direct upload is
//! unavailable it falls back to the local API `file-put` endpoint.

use crate::core::CancellationToken;
use crate::taildrop::model::{
    NOT_RUNNING, Target, WaitingFile, encode_path_segment, parse_targets, parse_waiting_files,
    safe_filename, unique_destination,
};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::{Host, Url};

const LOCAL_HOST: &str = "local-tailscaled.sock";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
const STREAM_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_STATUS_BODY: usize = 16 * 1024 * 1024;
const MAX_INBOX_BODY: usize = 4 * 1024 * 1024;
const MAX_RESPONSE_BODY: usize = 64 * 1024;
const UPLOAD_BUFFER_BYTES: usize = 1024 * 1024;
const RECEIVE_BUFFER_BYTES: usize = 256 * 1024;

/// Where a send should travel. `Auto` is production: direct PeerAPI first and
/// local API fallback. The other modes exist so benchmarks can compare both
/// real paths without duplicating transport code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UploadMode {
    Auto,
    PeerApi,
    LocalApi,
}

#[derive(Clone, Debug, Default)]
pub struct BackendSnapshot {
    pub targets: Vec<Target>,
    pub waiting: Vec<WaitingFile>,
}

#[derive(Clone, Copy, Debug)]
pub struct UploadOutcome {
    pub bytes: u64,
    pub elapsed: Duration,
}

#[derive(Clone, Debug)]
pub struct SavedFile {
    pub path: PathBuf,
    pub bytes: u64,
}

/// The provider's view of the outside world. Production uses [`NativeBackend`];
/// tests inject a deterministic fake with no Tailscale daemon.
pub trait TaildropBackend: Send + Sync {
    fn snapshot(&self) -> Result<BackendSnapshot>;
    fn upload_file(
        &self,
        target: &Target,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<UploadOutcome>;
    fn upload_bytes(
        &self,
        target: &Target,
        name: &str,
        bytes: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<UploadOutcome>;
    fn save_waiting(
        &self,
        file: &WaitingFile,
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<SavedFile>;
    fn delete_waiting(&self, file: &WaitingFile) -> Result<()>;
    fn clipboard_text(&self) -> Result<Option<String>>;
}

pub struct NativeBackend {
    socket: PathBuf,
    mode: UploadMode,
}

impl NativeBackend {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            mode: UploadMode::Auto,
        }
    }

    pub fn with_mode(socket: PathBuf, mode: UploadMode) -> Self {
        Self { socket, mode }
    }

    fn api(&self) -> LocalApi {
        LocalApi {
            socket: self.socket.clone(),
        }
    }

    fn upload_file_direct(
        &self,
        target: &Target,
        path: &Path,
        name: &str,
        size: u64,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let urls = target.ordered_peer_api_urls();
        if urls.is_empty() {
            bail!("{} has no PeerAPI address", target.display_name());
        }
        let mut last_error = None;
        for url in urls {
            match upload_to_peer_url(url, name, path, size, cancellation) {
                Ok(()) => return Ok(()),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("direct upload failed")))
    }
}

impl TaildropBackend for NativeBackend {
    fn snapshot(&self) -> Result<BackendSnapshot> {
        let api = self.api();
        let status = api
            .get_bytes("/localapi/v0/status", CONTROL_TIMEOUT, MAX_STATUS_BODY)
            .map_err(|error| anyhow::anyhow!("{NOT_RUNNING}: {error}"))?;
        let targets = parse_targets(&status)?;
        let inbox = api
            .get_bytes("/localapi/v0/files/", CONTROL_TIMEOUT, MAX_INBOX_BODY)
            .context("reading the Taildrop inbox")?;
        let waiting = parse_waiting_files(&inbox)?;
        Ok(BackendSnapshot { targets, waiting })
    }

    fn upload_file(
        &self,
        target: &Target,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<UploadOutcome> {
        let metadata = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
        if !metadata.is_file() {
            bail!("{} is not a regular file", path.display());
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| anyhow::anyhow!("file name is not valid UTF-8"))?
            .to_owned();
        if !safe_filename(&name) {
            bail!("file name cannot be sent through Taildrop");
        }
        let size = metadata.len();
        let started = Instant::now();
        match self.mode {
            UploadMode::PeerApi => {
                self.upload_file_direct(target, path, &name, size, cancellation)?
            }
            UploadMode::LocalApi => {
                self.api()
                    .put_file(&target.stable_id, &name, path, size, cancellation)?
            }
            UploadMode::Auto => {
                if self
                    .upload_file_direct(target, path, &name, size, cancellation)
                    .is_err()
                {
                    self.api()
                        .put_file(&target.stable_id, &name, path, size, cancellation)?;
                }
            }
        }
        Ok(UploadOutcome {
            bytes: size,
            elapsed: started.elapsed(),
        })
    }

    fn upload_bytes(
        &self,
        target: &Target,
        name: &str,
        bytes: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<UploadOutcome> {
        if !safe_filename(name) {
            bail!("file name cannot be sent through Taildrop");
        }
        let size = bytes.len() as u64;
        let started = Instant::now();
        match self.mode {
            UploadMode::PeerApi => upload_bytes_direct(target, name, bytes, cancellation)?,
            UploadMode::LocalApi => {
                self.api()
                    .put_bytes(&target.stable_id, name, bytes, cancellation)?
            }
            UploadMode::Auto => {
                if upload_bytes_direct(target, name, bytes, cancellation).is_err() {
                    self.api()
                        .put_bytes(&target.stable_id, name, bytes, cancellation)?;
                }
            }
        }
        Ok(UploadOutcome {
            bytes: size,
            elapsed: started.elapsed(),
        })
    }

    fn save_waiting(
        &self,
        file: &WaitingFile,
        destination_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<SavedFile> {
        if !safe_filename(&file.name) {
            bail!("incoming Taildrop file name is invalid");
        }
        fs::create_dir_all(destination_dir)
            .with_context(|| format!("creating {}", destination_dir.display()))?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_name = format!(".maccer-taildrop-{}-{nonce}.part", std::process::id());
        let temp_path = destination_dir.join(temp_name);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .with_context(|| format!("creating {}", temp_path.display()))?;
        let result = (|| -> Result<u64> {
            let api = self.api();
            let mut stream = api.connect(STREAM_TIMEOUT)?;
            let path = format!("/localapi/v0/files/{}", encode_path_segment(&file.name));
            write_request_head(&mut stream, "GET", &path, LOCAL_HOST, None, &[])?;
            let mut reader = BufReader::new(&mut stream);
            let (status, headers) = read_response_head(&mut reader)?;
            if !(200..300).contains(&status) {
                let body =
                    read_body_bytes(&mut reader, &headers, MAX_RESPONSE_BODY).unwrap_or_default();
                bail!(
                    "Taildrop inbox download failed (HTTP {status}){}",
                    body_suffix(&body)
                );
            }
            let bytes = copy_body_cancellable(
                &mut reader,
                &headers,
                &mut output,
                cancellation,
                RECEIVE_BUFFER_BYTES,
            )?;
            output.flush()?;
            Ok(bytes)
        })();
        drop(output);
        let bytes = match result {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                return Err(error);
            }
        };
        let destination = unique_destination(destination_dir, &file.name);
        if let Err(error) = fs::rename(&temp_path, &destination) {
            let _ = fs::remove_file(&temp_path);
            return Err(error).with_context(|| format!("saving {}", destination.display()));
        }
        Ok(SavedFile {
            path: destination,
            bytes,
        })
    }

    fn delete_waiting(&self, file: &WaitingFile) -> Result<()> {
        if !safe_filename(&file.name) {
            bail!("incoming Taildrop file name is invalid");
        }
        self.api().delete_file(&file.name)
    }

    fn clipboard_text(&self) -> Result<Option<String>> {
        crate::macos::clipboard::read_text()
    }
}

struct LocalApi {
    socket: PathBuf,
}

impl LocalApi {
    fn connect(&self, timeout: Duration) -> Result<std::os::unix::net::UnixStream> {
        let stream = std::os::unix::net::UnixStream::connect(&self.socket)
            .with_context(|| format!("connecting to {}", self.socket.display()))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(stream)
    }

    fn request_bytes(
        &self,
        method: &str,
        path: &str,
        timeout: Duration,
        max_body: usize,
    ) -> Result<(u16, Vec<u8>)> {
        let mut stream = self.connect(timeout)?;
        write_request_head(&mut stream, method, path, LOCAL_HOST, None, &[])?;
        let mut reader = BufReader::new(&mut stream);
        let (status, headers) = read_response_head(&mut reader)?;
        let body = read_body_bytes(&mut reader, &headers, max_body)?;
        Ok((status, body))
    }

    fn get_bytes(&self, path: &str, timeout: Duration, max_body: usize) -> Result<Vec<u8>> {
        let (status, body) = self.request_bytes("GET", path, timeout, max_body)?;
        if !(200..300).contains(&status) {
            bail!(
                "Tailscale local API {path} returned HTTP {status}{}",
                body_suffix(&body)
            );
        }
        Ok(body)
    }

    fn delete_file(&self, name: &str) -> Result<()> {
        let path = format!("/localapi/v0/files/{}", encode_path_segment(name));
        let (status, body) =
            self.request_bytes("DELETE", &path, CONTROL_TIMEOUT, MAX_RESPONSE_BODY)?;
        if !(200..300).contains(&status) {
            bail!(
                "deleting the incoming file failed (HTTP {status}){}",
                body_suffix(&body)
            );
        }
        Ok(())
    }

    fn put_file(
        &self,
        stable_id: &str,
        name: &str,
        path: &Path,
        size: u64,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if stable_id.is_empty() || !safe_filename(name) {
            bail!("invalid Taildrop upload target");
        }
        let mut stream = self.connect(STREAM_TIMEOUT)?;
        let endpoint = format!(
            "/localapi/v0/file-put/{}/{}",
            encode_path_segment(stable_id),
            encode_path_segment(name)
        );
        let source = UploadSource::File { path, size };
        let head = request_head("PUT", &endpoint, LOCAL_HOST, source.size(), &[]);
        upload_over_stream(&mut stream, head.as_bytes(), &source, cancellation, 0)
    }
}

// `put_file` needs the byte source for in-memory sends. Keep it callable by
// bytes without allocating a fake file: the provider uses `upload_bytes`,
// which currently routes through this helper below.
impl LocalApi {
    fn put_bytes(
        &self,
        stable_id: &str,
        name: &str,
        bytes: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if stable_id.is_empty() || !safe_filename(name) {
            bail!("invalid Taildrop upload target");
        }
        let mut stream = self.connect(STREAM_TIMEOUT)?;
        let path = format!(
            "/localapi/v0/file-put/{}/{}",
            encode_path_segment(stable_id),
            encode_path_segment(name)
        );
        let source = UploadSource::Bytes(bytes);
        let head = request_head("PUT", &path, LOCAL_HOST, source.size(), &[]);
        upload_over_stream(&mut stream, head.as_bytes(), &source, cancellation, 0)
    }
}

enum UploadSource<'a> {
    File { path: &'a Path, size: u64 },
    Bytes(&'a [u8]),
}

impl UploadSource<'_> {
    fn size(&self) -> u64 {
        match self {
            Self::File { size, .. } => *size,
            Self::Bytes(bytes) => bytes.len() as u64,
        }
    }
}

fn upload_body_to_peer(
    url: &str,
    name: &str,
    path: &Path,
    size: u64,
    cancellation: &CancellationToken,
) -> Result<()> {
    let (addr, host_header) = peer_address(url)?;
    let mut stream = connect_with_timeout(addr, Duration::from_secs(5))
        .with_context(|| format!("connecting to PeerAPI {url}"))?;
    stream.set_read_timeout(Some(STREAM_TIMEOUT))?;
    stream.set_write_timeout(Some(STREAM_TIMEOUT))?;
    let _ = stream.set_nodelay(true);
    let request_path = format!("/v0/put/{}", encode_path_segment(name));
    let head = request_head("PUT", &request_path, &host_header, size, &[]);
    let source = UploadSource::File { path, size };
    upload_over_stream(&mut stream, head.as_bytes(), &source, cancellation, 0)
}

fn upload_to_peer_url(
    url: &str,
    name: &str,
    path: &Path,
    size: u64,
    cancellation: &CancellationToken,
) -> Result<()> {
    upload_body_to_peer(url, name, path, size, cancellation)
}

fn upload_bytes_direct(
    target: &Target,
    name: &str,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> Result<()> {
    let urls = target.ordered_peer_api_urls();
    if urls.is_empty() {
        bail!("{} has no PeerAPI address", target.display_name());
    }
    let mut last_error = None;
    for url in urls {
        let result = (|| -> Result<()> {
            let (addr, host_header) = peer_address(url)?;
            let mut stream = connect_with_timeout(addr, Duration::from_secs(5))
                .with_context(|| format!("connecting to PeerAPI {url}"))?;
            stream.set_read_timeout(Some(STREAM_TIMEOUT))?;
            stream.set_write_timeout(Some(STREAM_TIMEOUT))?;
            let _ = stream.set_nodelay(true);
            let request_path = format!("/v0/put/{}", encode_path_segment(name));
            let head = request_head("PUT", &request_path, &host_header, bytes.len() as u64, &[]);
            let source = UploadSource::Bytes(bytes);
            upload_over_stream(&mut stream, head.as_bytes(), &source, cancellation, 0)
        })();
        match result {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("direct upload failed")))
}

fn connect_with_timeout(addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    TcpStream::connect_timeout(&addr, timeout)
}

fn peer_address(url: &str) -> Result<(SocketAddr, String)> {
    let parsed = Url::parse(url).with_context(|| format!("invalid PeerAPI URL {url}"))?;
    if parsed.scheme() != "http" {
        bail!("PeerAPI URL must use http");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("PeerAPI URL must not carry credentials");
    }
    let port = parsed.port().unwrap_or(80);
    let host = parsed.host().context("PeerAPI URL has no host")?;
    let addr = match host {
        Host::Ipv4(ip) => SocketAddr::new(ip.into(), port),
        Host::Ipv6(ip) => SocketAddr::new(ip.into(), port),
        Host::Domain(domain) => (domain, port)
            .to_socket_addrs()
            .context("resolving PeerAPI host")?
            .next()
            .context("PeerAPI host did not resolve")?,
    };
    let host_header = parsed[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
    Ok((addr, host_header))
}

fn request_head(
    method: &str,
    path: &str,
    host: &str,
    content_length: u64,
    extra: &[(&str, &str)],
) -> String {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {content_length}\r\nConnection: close\r\n"
    );
    for (key, value) in extra {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str("\r\n");
    head
}

fn write_request_head<W: Write>(
    stream: &mut W,
    method: &str,
    path: &str,
    host: &str,
    content_length: Option<u64>,
    extra: &[(&str, &str)],
) -> Result<()> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(length) = content_length {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    for (key, value) in extra {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    Ok(())
}

fn upload_over_stream<S: Read + Write + AsRawFd>(
    stream: &mut S,
    head: &[u8],
    source: &UploadSource<'_>,
    cancellation: &CancellationToken,
    _unused: usize,
) -> Result<()> {
    if cancellation.is_cancelled() {
        bail!("Taildrop upload cancelled");
    }
    stream.write_all(head)?;
    let bytes = match source {
        UploadSource::File { path, size } => {
            let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
            send_file_body(&file, *size, stream, stream.as_raw_fd(), cancellation)?
        }
        UploadSource::Bytes(bytes) => {
            write_cancellable(stream, bytes, cancellation)?;
            bytes.len() as u64
        }
    };
    let _ = bytes;
    let mut reader = BufReader::new(stream);
    let (status, headers) = read_response_head(&mut reader)?;
    let body = read_body_bytes(&mut reader, &headers, MAX_RESPONSE_BODY)?;
    if !(200..300).contains(&status) {
        bail!(
            "Taildrop upload failed (HTTP {status}){}",
            body_suffix(&body)
        );
    }
    Ok(())
}

fn send_file_body<S: Write>(
    file: &File,
    size: u64,
    stream: &mut S,
    stream_fd: i32,
    cancellation: &CancellationToken,
) -> Result<u64> {
    if size == 0 {
        return Ok(0);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (stream, size);
        let mut offset = 0i64;
        let total = size as i64;
        while offset < total {
            if cancellation.is_cancelled() {
                bail!("Taildrop upload cancelled");
            }
            let mut len = (total - offset) as libc::off_t;
            // SAFETY: both descriptors are valid open files/sockets owned by
            // this call, `len` is writable, and no header/trailer iovec is used.
            let result = unsafe {
                libc::sendfile(
                    file.as_raw_fd(),
                    stream_fd,
                    offset as libc::off_t,
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if result == 0 && len > 0 {
                offset += len as i64;
                continue;
            }
            if result == -1 {
                let error = io::Error::last_os_error();
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) {
                    continue;
                }
                return Err(error).context("streaming the file to Taildrop");
            }
            if len <= 0 {
                return Ok(offset as u64);
            }
            offset += len as i64;
        }
        Ok(offset as u64)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = stream_fd;
        let mut reader = BufReader::with_capacity(UPLOAD_BUFFER_BYTES, file);
        let mut buffer = vec![0u8; UPLOAD_BUFFER_BYTES];
        let mut remaining = size;
        let mut sent = 0u64;
        while remaining > 0 {
            if cancellation.is_cancelled() {
                bail!("Taildrop upload cancelled");
            }
            let want = remaining.min(buffer.len() as u64) as usize;
            let read = reader.read(&mut buffer[..want])?;
            if read == 0 {
                bail!("file ended before its declared size");
            }
            stream.write_all(&buffer[..read])?;
            remaining -= read as u64;
            sent += read as u64;
        }
        Ok(sent)
    }
}

fn write_cancellable<W: Write>(
    stream: &mut W,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> Result<()> {
    for chunk in bytes.chunks(UPLOAD_BUFFER_BYTES) {
        if cancellation.is_cancelled() {
            bail!("Taildrop upload cancelled");
        }
        stream.write_all(chunk)?;
    }
    Ok(())
}

struct ResponseHeaders {
    chunked: bool,
    content_length: Option<u64>,
}

fn read_response_head<R: BufRead>(reader: &mut R) -> Result<(u16, ResponseHeaders)> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.is_empty() {
        bail!("empty HTTP response");
    }
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid HTTP status line"))?;
    let mut chunked = false;
    let mut content_length = None;
    let mut total = line.len();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            bail!("connection closed inside HTTP headers");
        }
        total += read;
        if total > MAX_HEADER_BYTES {
            bail!("HTTP headers exceed the accepted bound");
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if key == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if key == "content-length" {
                content_length = value.parse::<u64>().ok();
            }
        }
    }
    Ok((
        status,
        ResponseHeaders {
            chunked,
            content_length,
        },
    ))
}

fn read_body_bytes<R: BufRead>(
    reader: &mut R,
    headers: &ResponseHeaders,
    max: usize,
) -> Result<Vec<u8>> {
    if headers.chunked {
        let mut chunked = ChunkedReader::new(reader);
        let mut body = Vec::new();
        chunked
            .by_ref()
            .take((max + 1) as u64)
            .read_to_end(&mut body)?;
        if body.len() > max {
            bail!("HTTP response body exceeds the accepted bound");
        }
        Ok(body)
    } else if let Some(length) = headers.content_length {
        if length > max as u64 {
            bail!("HTTP response body exceeds the accepted bound");
        }
        let mut body = vec![0u8; length as usize];
        reader.read_exact(&mut body)?;
        Ok(body)
    } else {
        let mut body = Vec::new();
        reader
            .by_ref()
            .take((max + 1) as u64)
            .read_to_end(&mut body)?;
        if body.len() > max {
            bail!("HTTP response body exceeds the accepted bound");
        }
        Ok(body)
    }
}

fn copy_body_cancellable<R: BufRead, W: Write>(
    reader: &mut R,
    headers: &ResponseHeaders,
    writer: &mut W,
    cancellation: &CancellationToken,
    buffer_size: usize,
) -> Result<u64> {
    if headers.chunked {
        let mut chunked = ChunkedReader::new(reader);
        copy_cancellable(&mut chunked, writer, cancellation, buffer_size, None)
    } else if let Some(length) = headers.content_length {
        let mut limited = reader.take(length);
        let bytes = copy_cancellable(
            &mut limited,
            writer,
            cancellation,
            buffer_size,
            Some(length),
        )?;
        if bytes != length {
            bail!("incoming Taildrop file ended before its declared length");
        }
        Ok(bytes)
    } else {
        copy_cancellable(reader, writer, cancellation, buffer_size, None)
    }
}

fn copy_cancellable<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    buffer_size: usize,
    limit: Option<u64>,
) -> Result<u64> {
    let mut buffer = vec![0u8; buffer_size.max(8 * 1024)];
    let mut total = 0u64;
    loop {
        if cancellation.is_cancelled() {
            bail!("Taildrop download cancelled");
        }
        let wanted = match limit {
            Some(limit) => buffer.len().min(limit.saturating_sub(total) as usize),
            None => buffer.len(),
        };
        if wanted == 0 {
            break;
        }
        let read = reader.read(&mut buffer[..wanted])?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        total += read as u64;
    }
    Ok(total)
}

struct ChunkedReader<'a, R: BufRead> {
    reader: &'a mut R,
    remaining: usize,
    done: bool,
}

impl<'a, R: BufRead> ChunkedReader<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader,
            remaining: 0,
            done: false,
        }
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self.reader.read_line(&mut line)?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "chunked body ended before a size line",
                ));
            }
            if line == "\r\n" || line == "\n" {
                continue;
            }
            break;
        }
        let size = line
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        let size = usize::from_str_radix(size, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            // Consume trailers through the terminating blank line.
            loop {
                line.clear();
                let read = self.reader.read_line(&mut line)?;
                if read == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            self.done = true;
            return Ok(());
        }
        self.remaining = size;
        Ok(())
    }
}

impl<R: BufRead> Read for ChunkedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.next_chunk()?;
            if self.done {
                return Ok(0);
            }
        }
        let limit = buf.len().min(self.remaining);
        let read = self.reader.read(&mut buf[..limit])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "chunked body ended early",
            ));
        }
        self.remaining -= read;
        if self.remaining == 0 {
            let mut crlf = [0u8; 2];
            self.reader.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunked body missing CRLF",
                ));
            }
        }
        Ok(read)
    }
}

fn body_suffix(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {}", trimmed.chars().take(200).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taildrop::model::parse_targets;
    use serde_json::json;
    use std::{
        io::Cursor,
        os::unix::net::UnixListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    fn parse_chunked(raw: &[u8]) -> Vec<u8> {
        let mut reader = BufReader::new(Cursor::new(raw));
        let mut chunked = ChunkedReader::new(&mut reader);
        let mut out = Vec::new();
        chunked.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn chunked_responses_decode_sizes_extensions_and_trailers() {
        assert_eq!(
            parse_chunked(b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n"),
            b"hello world"
        );
        let mut reader = BufReader::new(Cursor::new(&b"zz\r\n"[..]));
        let mut out = Vec::new();
        assert!(
            ChunkedReader::new(&mut reader)
                .read_to_end(&mut out)
                .is_err()
        );
    }

    #[test]
    fn peer_urls_parse_ipv4_ipv6_and_preserve_authority() {
        let (addr, host) = peer_address("http://100.97.72.48:36260").unwrap();
        assert_eq!(addr, "100.97.72.48:36260".parse().unwrap());
        assert_eq!(host, "100.97.72.48:36260");
        let (addr, host) = peer_address("http://[fd7a::1]:57573").unwrap();
        assert_eq!(addr.port(), 57573);
        assert_eq!(host, "[fd7a::1]:57573");
        assert!(peer_address("https://100.1.1.1:1").is_err());
        assert!(peer_address("http://user:pass@100.1.1.1:1").is_err());
    }

    fn target(url: &str) -> Target {
        Target {
            stable_id: "stable".into(),
            hostname: "peer".into(),
            dns_name: "peer.tail.ts.net.".into(),
            os: "linux".into(),
            ips: vec!["100.1.1.1".into()],
            peer_api_urls: vec![url.into()],
            relay: "sin".into(),
        }
    }

    #[test]
    fn direct_peer_upload_streams_body_and_checks_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let path_seen = Arc::new(Mutex::new(String::new()));
        let got = received.clone();
        let seen = path_seen.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            *seen.lock().unwrap() = request_line;
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            *got.lock().unwrap() = body;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}\n")
                .unwrap();
        });
        let path = tempfile::NamedTempFile::new().unwrap();
        fs::write(path.path(), b"payload bytes").unwrap();
        let target = target(&format!("http://{addr}"));
        let backend = NativeBackend::with_mode(PathBuf::from("/nonexistent"), UploadMode::PeerApi);
        let token = CancellationToken::default();
        let outcome = backend.upload_file(&target, path.path(), &token).unwrap();
        assert_eq!(outcome.bytes, 13);
        server.join().unwrap();
        assert_eq!(*received.lock().unwrap(), b"payload bytes");
        assert!(path_seen.lock().unwrap().starts_with("PUT /v0/put/"));
    }

    #[test]
    fn local_api_snapshot_delete_save_and_fallback_put_work_over_a_unix_socket() {
        // A tiny real HTTP/1.1 server on the Unix socket exercises status,
        // inbox listing, chunked file download, delete and file-put fallback.
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tailscaled.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let state = Arc::new(Mutex::new(Vec::<String>::new()));
        let worker_state = state.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => break,
                };
                let mut stream = stream;
                let _ = stream.set_nonblocking(false);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut request_body = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = reader.read_exact(&mut request_body);
                }
                let method_path: Vec<&str> = request_line.split_whitespace().take(2).collect();
                let method = method_path.first().copied().unwrap_or("");
                let path = method_path.get(1).copied().unwrap_or("");
                worker_state
                    .lock()
                    .unwrap()
                    .push(format!("{method} {path}"));
                let _ = &request_body;
                match (method, path) {
                    ("GET", "/localapi/v0/status") => {
                        let body = br#"{"BackendState":"Running","Peer":{"k":{"ID":"stable","HostName":"Laptop","Online":true,"TaildropTarget":1,"TailscaleIPs":["100.1.1.1"],"PeerAPIURL":["http://100.1.1.1:1"],"OS":"linux","Relay":"sin"}}}"#;
                        let head =
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    ("GET", "/localapi/v0/files/") => {
                        let body = br#"[{"Name":"hello.txt","Size":5}]"#;
                        let head =
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    ("GET", "/localapi/v0/files/hello.txt") => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
                        );
                    }
                    ("DELETE", "/localapi/v0/files/old.txt") => {
                        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                    }
                    ("PUT", p) if p.starts_with("/localapi/v0/file-put/stable/") => {
                        let _ =
                            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}\n");
                    }
                    _ => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnope");
                    }
                }
            }
        });
        let backend = NativeBackend::with_mode(socket.clone(), UploadMode::LocalApi);
        let snapshot = backend.snapshot().unwrap();
        assert_eq!(snapshot.targets.len(), 1);
        assert_eq!(snapshot.targets[0].display_name(), "Laptop");
        assert_eq!(snapshot.waiting.len(), 1);
        assert_eq!(snapshot.waiting[0].name, "hello.txt");

        let receive_dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::default();
        let saved = backend
            .save_waiting(&snapshot.waiting[0], receive_dir.path(), &token)
            .unwrap();
        assert_eq!(std::fs::read(&saved.path).unwrap(), b"hello");
        assert_eq!(saved.bytes, 5);
        backend
            .delete_waiting(&WaitingFile {
                name: "old.txt".into(),
                size: 0,
            })
            .unwrap();

        let uploaded = backend
            .upload_bytes(&snapshot.targets[0], "clipboard.txt", b"clip data", &token)
            .unwrap();
        assert_eq!(uploaded.bytes, 9);
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        let logged = state.lock().unwrap().join("\n");
        assert!(
            logged.contains("DELETE /localapi/v0/files/old.txt"),
            "{logged}"
        );
        assert!(
            logged.contains("PUT /localapi/v0/file-put/stable/clipboard.txt"),
            "{logged}"
        );
    }

    #[test]
    fn cancellation_is_reported_before_upload_starts() {
        let target = target("http://127.0.0.1:1");
        let backend = NativeBackend::with_mode(PathBuf::from("/nonexistent"), UploadMode::PeerApi);
        let token = CancellationToken::default();
        token.cancel();
        assert!(
            backend
                .upload_bytes(&target, "a.txt", b"hello", &token)
                .is_err()
        );
    }

    #[test]
    fn unreachable_local_api_is_a_clear_error() {
        let backend = NativeBackend::new(PathBuf::from("/nonexistent/tailscaled.sock"));
        let error = backend.snapshot().unwrap_err().to_string();
        assert!(error.contains(NOT_RUNNING), "{error}");
    }

    #[test]
    fn parse_targets_accepts_peer_api_url_payloads_from_native_status() {
        // Keep the parser's expected field names aligned with the fixture used
        // by `parse_targets` itself.
        let body = serde_json::to_vec(&json!({
            "BackendState": "Running",
            "Peer": {
                "k": {
                    "ID": "stable",
                    "HostName": "Peer",
                    "Online": true,
                    "TaildropTarget": 1,
                    "PeerAPIURL": ["http://100.1.1.1:41641"]
                }
            }
        }))
        .unwrap();
        let targets = parse_targets(&body).unwrap();
        assert_eq!(targets[0].stable_id, "stable");
    }
}
