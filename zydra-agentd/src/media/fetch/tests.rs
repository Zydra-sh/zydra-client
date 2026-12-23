// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

#[test]
fn an_address_is_read_strictly_and_names_its_whole_host() {
    let shown = |src: &str| Address::parse(src).map(|address| address.shown());
    assert_eq!(shown("https://Images.example.com:8443/a.png?x#y").as_deref(), Some("images.example.com:8443"));
    assert_eq!(shown("http://example.org").as_deref(), Some("example.org"));
    assert_eq!(shown("https://[2606:4700::1111]:444/a.png").as_deref(), Some("[2606:4700::1111]:444"));
    assert_eq!(shown("http://93.184.215.14/a.png").as_deref(), Some("93.184.215.14"));
    for refused in [
        "ftp://example.org/a.png", "https://user@example.org/a.png", "https://good.example\\@evil.example/a.png", "https://good.example@evil.example/a.png",
        "https://{a,b}.example/a.png", "https://ex ample.org/a.png", "https://example.org./a.png", "https://b\u{fc}cher.example/a.png", "https:///a.png", "https://example.org:99999/a.png", "https://example.org:+80/a.png",
        "http://127.1/a.png", "http://2130706433/a.png", "http://0x7f000001/a.png", "http://0177.0.0.1/a.png", "http://[::1/a.png", "http://[fe80::1%25eth0]/a.png",
        "http://-a.example/a.png", "http://a-.example/a.png", "http://a.-b.example/a.png", "https://pictures.example-/a.png",
    ] {
        assert_eq!(shown(refused), None, "{refused}");
    }
}

#[test]
fn only_addresses_on_the_internet_are_public() {
    let is_public = |text: &str| public(text.parse().unwrap());
    for ip in ["93.184.215.14", "1.1.1.1", "172.15.0.1", "172.32.0.1", "100.63.0.1", "2606:4700::1111", "2a00:1450:4001::1", "::ffff:1.1.1.1", "64:ff9b::101:101"] {
        assert!(is_public(ip), "{ip}");
    }
    for ip in [
        "127.0.0.1", "127.255.0.1", "0.0.0.0", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.100.100.100", "192.0.0.1", "192.0.2.1", "198.18.0.1", "224.0.0.1", "255.255.255.255",
        "::", "::1", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "2001:db8::1", "2001::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::1", "::127.0.0.1",
    ] {
        assert!(!is_public(ip), "{ip}");
    }
}

/// A web server on this machine that answers each path with `answer` and
/// keeps the request lines.
fn server(answer: fn(&str) -> Vec<u8>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok_and(|read| read > 2) {
                header.clear();
            }
            let path = line.split(' ').nth(1).unwrap_or("").to_owned();
            kept.lock().unwrap().push(path.clone());
            let _ = (&stream).write_all(&answer(&path));
        }
    });
    (port, asked)
}

fn ok(body: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
}

fn to(place: &str) -> Vec<u8> {
    format!("HTTP/1.1 302 Found\r\nLocation: {place}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

/// Names of tests: `inside.example` is on a private network, `slow.example`
/// never resolves in time, every other one is this machine, taken for a
/// public one.
fn net() -> Option<Net> {
    let curl = std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join("curl")).find(|path| path.is_file())?;
    Some(Net {
        curl,
        resolve: |host, _| match host {
            "inside.example" => Ok(vec!["10.0.0.7".parse().unwrap()]),
            "slow.example" => {
                std::thread::sleep(Duration::from_secs(60));
                Ok(Vec::new())
            }
            "gone.example" => Err(std::io::Error::other("no such name")),
            _ => Ok(vec!["10.0.0.7".parse().unwrap(), "127.0.0.1".parse().unwrap()]),
        },
        allowed: |ip| ip.is_loopback(),
        limit: Duration::from_secs(5),
    })
}

fn into(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("zydra-fetch-{name}-{}", std::process::id()))
}

/// curl's globs are off: a range in a path is one request for that path.
#[test]
fn a_range_in_a_url_is_one_request() {
    let Some(net) = net() else { return println!("no curl here: not tested") };
    let (port, asked) = server(|_| ok("picture"));
    let file = into("glob");
    fetch(&format!("http://pictures.example:{port}/[1-100000].png?{{a,b}}"), &file, 100, &net).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "picture");
    assert_eq!(*asked.lock().unwrap(), ["/[1-100000].png?{a,b}"]);
    let _ = std::fs::remove_file(file);
}

/// Nothing private is asked, by its name, its number or a redirect; a
/// redirect to plain http is not followed either.
#[test]
fn a_private_address_is_never_asked_not_even_by_a_redirect() {
    let Some(net) = net() else { return println!("no curl here: not tested") };
    let (port, asked) = server(|path| match path {
        "/private" => to("https://inside.example/admin?delete=1"),
        "/number" => to("https://10.0.0.7/admin"),
        "/plain" => to("http://pictures.example/a.png"),
        _ => to("/again"),
    });
    let file = into("private");
    let get = |src: String| fetch(&src, &file, 100, &net).unwrap_err();
    assert_eq!(get("http://inside.example/a.png".into()), PRIVATE);
    assert_eq!(get("http://192.168.1.1/a.png".into()), PRIVATE);
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(get(format!("http://pictures.example:{port}/private")), PRIVATE);
    assert_eq!(get(format!("http://pictures.example:{port}/number")), PRIVATE);
    assert_eq!(get(format!("http://pictures.example:{port}/plain")), NOT_FETCHED);
    assert_eq!(get(format!("http://pictures.example:{port}/loop")), NOT_FETCHED, "its redirect is http too");
    assert_eq!(*asked.lock().unwrap(), ["/private", "/number", "/plain", "/loop"]);
    assert!(!file.exists());
    // As it is outside tests: this machine's own server is refused.
    let real = Net { curl: net.curl.clone(), ..Net::default() };
    assert_eq!(fetch(&format!("http://127.0.0.1:{port}/a.png"), &file, 100, &real).unwrap_err(), PRIVATE);
    assert_eq!(fetch(&format!("http://localhost:{port}/a.png"), &file, 100, &real).unwrap_err(), PRIVATE);
    assert_eq!(asked.lock().unwrap().len(), 4);
}

/// A body past the cap ends the fetch, said or not, and so does the clock,
/// also when the program that fetches ignores it.
#[test]
fn a_fetch_ends_at_its_size_and_at_its_time() {
    let Some(mut net) = net() else { return println!("no curl here: not tested") };
    let (port, _) = server(|path| match path {
        // No length: it ends with the connection.
        "/unsaid" => [b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec(), vec![b'x'; 3_000_000]].concat(),
        "/gone" => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        _ => ok(&"x".repeat(3_000_000)),
    });
    let file = into("size");
    let max = 2 * MIB;
    for path in ["said", "unsaid", "gone"] {
        assert!(fetch(&format!("http://pictures.example:{port}/{path}"), &file, max, &net).is_err(), "{path}");
        assert!(!file.exists(), "{path}: nothing is left");
    }
    net.limit = Duration::from_millis(300);
    let started = Instant::now();
    assert_eq!(fetch("http://slow.example/a.png", &file, max, &net).unwrap_err(), NOT_FETCHED);
    assert_eq!(fetch("http://gone.example/a.png", &file, max, &net).unwrap_err(), NOT_FETCHED);
    // A stand-in that never ends, with a child of its own.
    let stuck = into("stuck");
    std::fs::write(&stuck, "#!/bin/sh\nsleep 60 &\nwait\n").unwrap();
    std::fs::set_permissions(&stuck, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    net.curl = stuck.clone();
    assert_eq!(fetch("http://pictures.example/a.png", &file, max, &net).unwrap_err(), NOT_FETCHED);
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    let _ = std::fs::remove_file(stuck);
}

/// curl takes a `--resolve` entry that starts with `-` as "forget this
/// name", so such a host would be looked up again, unchecked: it is asked
/// nothing. A hyphen inside a name is one like any other.
#[test]
fn a_host_that_would_undo_the_pinning_is_never_asked() {
    let Some(net) = net() else { return println!("no curl here: not tested") };
    let (port, asked) = server(|_| ok("picture"));
    let file = into("hyphen");
    assert_eq!(fetch(&format!("http://-a.example:{port}/a.png"), &file, 100, &net).unwrap_err(), "not a plain web address");
    assert!(asked.lock().unwrap().is_empty());
    fetch(&format!("http://a-b.my-pictures.example:{port}/a.png"), &file, 100, &net).unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1);
    let _ = std::fs::remove_file(file);
}
