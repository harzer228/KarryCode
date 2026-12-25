use anyhow::Context;
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Preview {
    url: String,
    stopped: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Preview {
    pub fn start(root: &Path, entry: &str) -> Result<Self> {
        let root = root.canonicalize()?;
        let entry = if entry.is_empty() {
            "index.html"
        } else {
            entry
        };
        let entry = entry.replace('\\', "/");
        ensure!(
            !entry.split('/').any(|p| p.starts_with('.')
                || p.is_empty()
                || matches!(p, "profile" | "auth.json")),
            "{}",
            tr!("Недопустимый путь превью", "Invalid preview path")
        );
        let path = super::files::safe_path(&root, &entry).with_context(|| {
            tr!(
                "Укажи существующий HTML или SVG в entry. По умолчанию открывается index.html.",
                "Set entry to an existing HTML or SVG file. Default is index.html."
            )
        })?;
        ensure!(
            matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("htm" | "html" | "svg")
            ),
            "{}",
            tr!("Укажи HTML или SVG", "Choose an HTML or SVG file")
        );
        let root = path
            .parent()
            .context("Missing preview directory")?
            .to_owned();
        let entry = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid preview filename")?
            .to_owned();
        serve(&root, &entry)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/", listener.local_addr()?);
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let thread = thread::spawn(move || {
            let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                let mut index = 0;
                while index < workers.len() {
                    if workers[index].is_finished() {
                        let _ = workers.swap_remove(index).join();
                    } else {
                        index += 1;
                    }
                }
                if workers.len() == 16 {
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let root = root.clone();
                        let entry = entry.clone();
                        workers.push(thread::spawn(move || {
                            let _ = handle(stream, &root, &entry);
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25))
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Ok(Self {
            url,
            stopped,
            thread: Some(thread),
        })
    }
    pub fn url(&self) -> &str {
        &self.url
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
/// Reads one line with the deadline enforced between every chunk: after each
/// blocking read returns, the age of the whole request is checked again, so a
/// client that trickles bytes past the deadline is dropped mid-line.
fn read_line_before(reader: &mut impl BufRead, line: &mut String, deadline: Instant) -> Result<()> {
    let mut bytes = Vec::new();
    loop {
        ensure!(
            !deadline.saturating_duration_since(Instant::now()).is_zero(),
            "Preview request took too long"
        );
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if available.is_empty() {
            break;
        }
        ensure!(
            !deadline.saturating_duration_since(Instant::now()).is_zero(),
            "Preview request took too long"
        );
        match available.iter().position(|&byte| byte == b'\n') {
            Some(end) => {
                bytes.extend_from_slice(&available[..=end]);
                reader.consume(end + 1);
                break;
            }
            None => {
                let count = available.len();
                bytes.extend_from_slice(available);
                reader.consume(count);
            }
        }
    }
    let text = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    line.push_str(&text);
    Ok(())
}
fn handle(mut stream: TcpStream, root: &Path, entry: &str) -> Result<()> {
    use std::io::Read as _;
    // On Windows an accepted socket inherits the listener's non-blocking mode, which
    // would make reads fail with WouldBlock instead of honoring the timeouts below.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reader = BufReader::new(&stream).take(8192);
    let mut first = String::new();
    read_line_before(&mut reader, &mut first, deadline)?;
    let mut pieces = first.split_whitespace();
    let method = pieces.next().unwrap_or("");
    let target = pieces.next().unwrap_or("");
    let mut host = String::new();
    loop {
        let mut line = String::new();
        read_line_before(&mut reader, &mut line, deadline)?;
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            host = value.trim().to_owned();
        }
    }
    let expected = stream.local_addr()?.to_string();
    if host != expected || !matches!(method, "GET" | "HEAD") {
        return reply(stream, 403, "text/plain", b"Forbidden", true);
    }
    let part = target.split('?').next().unwrap_or("");
    if part == "/favicon.ico" {
        return reply(stream, 204, "image/x-icon", &[], false);
    }
    let relative = if part == "/" {
        entry
    } else {
        part.strip_prefix('/').unwrap_or("")
    };
    let (status, mime, data) =
        serve(root, relative).unwrap_or((404, "text/plain", b"Not found".to_vec()));
    if method == "HEAD" {
        return reply(stream, status, mime, &data, false);
    }
    stream.flush()?;
    reply(stream, status, mime, &data, true)
}
fn serve(root: &Path, rel: &str) -> Result<(u16, &'static str, Vec<u8>)> {
    ensure!(
        !rel.contains(['%', '\\'])
            && !rel.split('/').any(|part| part.is_empty()
                || part.starts_with('.')
                || matches!(part, "profile" | "auth.json")),
        "Invalid preview path"
    );
    let path: PathBuf = super::files::safe_path(root, rel)?;
    let kind = match path.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        _ => anyhow::bail!(tr!("Тип файла не поддерживается", "Unsupported asset type")),
    };
    let metadata = fs::metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 8 * 1024 * 1024,
        "Invalid preview asset"
    );
    Ok((200, kind, fs::read(path)?))
}

fn reply(mut stream: TcpStream, status: u16, mime: &str, data: &[u8], body: bool) -> Result<()> {
    let label = match status {
        200 => "OK",
        204 => "No Content",
        403 => "Forbidden",
        _ => "Not Found",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {label}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        data.len()
    )?;
    if body {
        stream.write_all(data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_line_is_read_before_the_deadline() {
        let mut reader = &b"GET / HTTP/1.1\n"[..];
        let mut line = String::new();
        read_line_before(
            &mut reader,
            &mut line,
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(line, "GET / HTTP/1.1\n");
    }

    #[test]
    fn a_request_that_outlives_the_deadline_is_dropped() {
        let mut reader = &b"GET / HTTP/1.1\n"[..];
        let mut line = String::new();
        assert!(read_line_before(&mut reader, &mut line, Instant::now()).is_err());
    }

    /// Hands out one byte per blocking read, 60 ms apart.
    struct TrickleReader {
        data: &'static [u8],
        sent: usize,
    }

    impl std::io::Read for TrickleReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let available = &self.data[self.sent..];
            let count = available.len().min(out.len()).min(1);
            out[..count].copy_from_slice(&available[..count]);
            Ok(count)
        }
    }

    impl BufRead for TrickleReader {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            std::thread::sleep(Duration::from_millis(60));
            Ok(&self.data[self.sent..(self.sent + 1).min(self.data.len())])
        }

        fn consume(&mut self, amount: usize) {
            self.sent += amount;
        }
    }

    #[test]
    fn a_read_that_runs_across_the_deadline_is_dropped_mid_line() {
        let mut reader = TrickleReader {
            data: b"GET / HTTP/1.1\n",
            sent: 0,
        };
        let mut line = String::new();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(150);
        assert!(read_line_before(&mut reader, &mut line, deadline).is_err());
        assert!(started.elapsed() >= Duration::from_millis(150));
    }
}

#[test]
fn preview_entry_serves_html_or_svg_inside_its_directory() -> Result<()> {
    use std::io::Read;
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("site"))?;
    fs::write(dir.path().join("site/demo.svg"), "<svg/>")?;
    fs::write(dir.path().join("site/style.css"), "html{}")?;
    assert!(Preview::start(dir.path(), "").is_err());
    assert!(Preview::start(dir.path(), "../demo.svg").is_err());
    assert!(Preview::start(dir.path(), "site/style.css").is_err());
    let preview = Preview::start(dir.path(), "site/demo.svg")?;
    let host = preview
        .url()
        .trim_start_matches("http://")
        .trim_end_matches('/');
    for (resource, expected) in [
        ("/", "<svg/>"),
        ("/style.css", "html{}"),
        ("/favicon.ico", "204 No Content"),
    ] {
        let mut client = TcpStream::connect(host)?;
        write!(client, "GET {resource} HTTP/1.1\r\nHost: {host}\r\n\r\n")?;
        let mut text = String::new();
        client.read_to_string(&mut text)?;
        assert!(text.contains(expected), "{text}");
    }
    Ok(())
}
