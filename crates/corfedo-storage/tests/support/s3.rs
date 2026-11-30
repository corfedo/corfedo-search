use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    thread,
    time::Duration,
};

pub struct Backend {
    pub endpoint: String,
    pub objects: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    pub fail_next: Arc<AtomicU16>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Backend {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let objects = Arc::new(Mutex::new(BTreeMap::new()));
        let fail_next = Arc::new(AtomicU16::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (o, f, s) = (objects.clone(), fail_next.clone(), stop.clone());
        let thread = thread::spawn(move || {
            let mut connections = Vec::new();
            while !s.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (o, f, s) = (o.clone(), f.clone(), s.clone());
                        connections.push(thread::spawn(move || {
                            let _ = serve(stream, &o, &f, &s);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            for connection in connections {
                connection.join().unwrap();
            }
        });
        Self {
            endpoint,
            objects,
            fail_next,
            stop,
            thread: Some(thread),
        }
    }

    pub fn client(&self) -> aws_sdk_s3::Client {
        let c = aws_sdk_s3::config::Builder::new()
            .behavior_version_latest()
            .region(aws_sdk_s3::config::Region::new("test-region"))
            .credentials_provider(aws_sdk_s3::config::Credentials::new(
                "test-key",
                "test-secret",
                None,
                None,
                "fixture",
            ))
            .endpoint_url(&self.endpoint)
            .force_path_style(true)
            .retry_config(aws_sdk_s3::config::retry::RetryConfig::standard().with_max_attempts(1))
            .build();
        aws_sdk_s3::Client::from_conf(c)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let result = self.thread.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn serve(
    mut stream: TcpStream,
    objects: &Mutex<BTreeMap<String, Vec<u8>>>,
    fail: &AtomicU16,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        let n = read_chunk(&mut stream, &mut buf, stop)?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(p) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]).to_string();
    let mut request = headers.lines().next().unwrap().split_whitespace();
    let method = request.next().unwrap();
    let key = request
        .next()
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_string();
    let length = headers
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    if headers
        .to_ascii_lowercase()
        .contains("expect: 100-continue")
    {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    while data.len() - header_end < length {
        let n = read_chunk(&mut stream, &mut buf, stop)?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
    }
    let failure = fail.swap(0, Ordering::AcqRel);
    let mut o = objects.lock().unwrap();
    let (status, body, size) = if failure != 0 {
        let b = b"<Error><Code>InternalError</Code></Error>".to_vec();
        (failure, b.clone(), b.len())
    } else {
        match method {
            "PUT" => {
                assert!(headers.to_ascii_lowercase().contains("if-none-match: *"));
                if let std::collections::btree_map::Entry::Vacant(e) = o.entry(key) {
                    e.insert(data[header_end..header_end + length].to_vec());
                    (200, vec![], 0)
                } else {
                    let b = b"<Error><Code>PreconditionFailed</Code></Error>".to_vec();
                    (412, b.clone(), b.len())
                }
            }
            "HEAD" => match o.get(&key) {
                Some(b) => (200, vec![], b.len()),
                None => (404, vec![], 0),
            },
            "GET" => match o.get(&key) {
                Some(b) => (200, b.clone(), b.len()),
                None => {
                    let b = b"<Error><Code>NoSuchKey</Code></Error>".to_vec();
                    (404, b.clone(), b.len())
                }
            },
            "DELETE" => {
                o.remove(&key);
                (204, vec![], 0)
            }
            _ => panic!("unexpected {method}"),
        }
    };
    let response = format!(
        "HTTP/1.1 {status} Response\r\nContent-Length: {size}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(response.as_bytes())?;
    stream.write_all(&body)?;
    Ok(())
}

fn read_chunk(
    stream: &mut TcpStream,
    buffer: &mut [u8],
    stop: &AtomicBool,
) -> std::io::Result<usize> {
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(0);
        }
        match stream.read(buffer) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            result => return result,
        }
    }
}
