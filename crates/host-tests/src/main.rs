//! Small network program that the host tests run inside a simulated container.
//!
//! - `echo PORT...` answers on every port, after printing `ready`.
//! - `connect ADDRESS:PORT` exits with 0 if an echo returns, and 3 if nothing answers.
//! - `hold ADDRESS:PORT` prints `open`, then echoes until an answer is missing.
//! - `until-cut ADDRESS:PORT` is the same, but then exits with 0.
//! - `send ADDRESS:PORT SIZE [SOURCE_PORT]` sends one UDP datagram.
//! - `resolve NAME` exits with 0 if the name has an address, and 3 if not.
//! - `flood ADDRESS:PORT MILLISECONDS` sends small UDP datagrams without a pause.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const ANSWER_TIMEOUT: Duration = Duration::from_millis(300);
const HOLD_LIMIT: Duration = Duration::from_secs(20);
/// Different from a refused connection, which would mean that the frame arrived.
const NO_ANSWER: u8 = 3;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["echo", ports @ ..] => echo(ports),
        ["connect", address] => connect(parse(address)).map(|_| ()),
        ["hold", address] => hold(parse(address)),
        ["until-cut", address] => until_cut(parse(address)),
        ["send", address, size] => send(parse(address), parse(size), 0),
        ["send", address, size, source] => send(parse(address), parse(size), parse(source)),
        ["resolve", name] => resolve(name),
        ["flood", address, milliseconds] => {
            flood(parse(address), Duration::from_millis(parse(milliseconds)))
        }
        _ => Err(io::Error::other("unknown command")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            ExitCode::from(NO_ANSWER)
        }
        Err(error) => {
            eprintln!("net-probe {args:?}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse<T: std::str::FromStr>(text: &str) -> T {
    text.parse()
        .unwrap_or_else(|_| panic!("invalid argument {text:?}"))
}

fn echo(ports: &[&str]) -> io::Result<()> {
    let listeners = ports
        .iter()
        .map(|port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, parse(port))))
        .collect::<io::Result<Vec<_>>>()?;
    println!("ready");
    let servers: Vec<_> = listeners
        .into_iter()
        .map(|listener| {
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    thread::spawn(move || answer(stream));
                }
            })
        })
        .collect();
    for server in servers {
        let _ = server.join();
    }
    Ok(())
}

fn answer(mut stream: TcpStream) {
    let mut byte = [0];
    while matches!(stream.read(&mut byte), Ok(1)) && stream.write_all(&byte).is_ok() {}
}

fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    exchange(&mut stream)?;
    Ok(stream)
}

fn exchange(stream: &mut TcpStream) -> io::Result<()> {
    stream.write_all(b"x")?;
    stream.read_exact(&mut [0])
}

fn hold(address: SocketAddr) -> io::Result<()> {
    let mut stream = connect(address)?;
    println!("open");
    let started = Instant::now();
    while started.elapsed() < HOLD_LIMIT {
        exchange(&mut stream)?;
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Like a program that takes the loss of its connection for a normal end.
fn until_cut(address: SocketAddr) -> io::Result<()> {
    match hold(address) {
        Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => Ok(()),
        ended => ended,
    }
}

fn resolve(name: &str) -> io::Result<()> {
    match (name, 0).to_socket_addrs() {
        Ok(_) => Ok(()),
        Err(error) => Err(io::Error::new(ErrorKind::TimedOut, error)),
    }
}

/// With port 0 the kernel chooses the source port.
fn udp_socket(address: SocketAddr, source: u16) -> io::Result<UdpSocket> {
    match address {
        SocketAddr::V4(_) => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, source)),
        SocketAddr::V6(_) => UdpSocket::bind((Ipv6Addr::UNSPECIFIED, source)),
    }
}

fn send(address: SocketAddr, size: usize, source: u16) -> io::Result<()> {
    udp_socket(address, source)?.send_to(&vec![0; size], address)?;
    Ok(())
}

fn flood(address: SocketAddr, duration: Duration) -> io::Result<()> {
    let socket = udp_socket(address, 0)?;
    let started = Instant::now();
    while started.elapsed() < duration {
        // A full queue is expected here, and the next datagram follows at once.
        let _ = socket.send_to(b"x", address);
    }
    Ok(())
}
