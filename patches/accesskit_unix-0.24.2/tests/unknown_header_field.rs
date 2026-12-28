//! In-house test for RUSTSEC-2026-0724: a message whose header has a field with a code that zbus
//! doesn't know must not end the connection it comes in on.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

use zbus::{Guid, connection::Builder, interface};

struct Echo;

#[interface(name = "org.accesskit.Test")]
impl Echo {
    fn ping(&self) -> u32 {
        7
    }
}

/// A little-endian call of `Ping` on `/`, with `extra` as the last field of its header.
fn ping(serial: u32, extra: &[u8]) -> Vec<u8> {
    let mut fields = Vec::new();
    for (code, signature, value) in [
        (1, b'o', "/"),
        (2, b's', "org.accesskit.Test"),
        (3, b's', "Ping"),
    ] {
        fields.resize(fields.len().next_multiple_of(8), 0);
        fields.extend([code, 1, signature, 0]);
        fields.extend(u32::try_from(value.len()).unwrap().to_le_bytes());
        fields.extend(value.as_bytes());
        fields.push(0);
    }
    if !extra.is_empty() {
        fields.resize(fields.len().next_multiple_of(8), 0);
        fields.extend(extra);
    }

    let mut message = vec![b'l', 1, 0, 1, 0, 0, 0, 0];
    message.extend(serial.to_le_bytes());
    message.extend(u32::try_from(fields.len()).unwrap().to_le_bytes());
    message.extend(fields);
    message.resize(message.len().next_multiple_of(8), 0);
    message
}

/// Reads one message and returns its body, or the error of a connection that is gone.
fn read_reply(peer: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let mut start = [0; 16];
    peer.read_exact(&mut start)?;
    let length = |at: usize| u32::from_le_bytes(start[at..at + 4].try_into().unwrap()) as usize;
    let mut rest = vec![0; length(12).next_multiple_of(8) + length(4)];
    peer.read_exact(&mut rest)?;
    Ok(rest.split_off(rest.len() - length(4)))
}

fn read_line(peer: &mut UnixStream) -> String {
    let mut line = Vec::new();
    while !line.ends_with(b"\r\n") {
        let mut byte = [0];
        peer.read_exact(&mut byte).unwrap();
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

#[test]
fn a_connection_outlives_a_message_with_an_unknown_header_field() {
    let (mut peer, served) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let connection = zbus::block_on(
            Builder::unix_stream(served)
                .server(Guid::generate())
                .p2p()
                .serve_at("/", Echo)
                .build(),
        )
        .unwrap();
        // zbus's helper thread runs the connection from here on.
        let _ = wait.recv();
        drop(connection);
    });

    peer.write_all(b"\0AUTH EXTERNAL\r\n").unwrap();
    assert_eq!(read_line(&mut peer), "DATA\r\n");
    peer.write_all(b"DATA\r\n").unwrap();
    assert!(read_line(&mut peer).starts_with("OK "));
    peer.write_all(b"BEGIN\r\n").unwrap();

    peer.write_all(&ping(1, &[])).unwrap();
    assert_eq!(read_reply(&mut peer).unwrap(), 7_u32.to_le_bytes());

    // Field 10, a string, which no version of the D-Bus specification defines.
    let unknown = [10, 1, b's', 0, 1, 0, 0, 0, b'x', 0];
    peer.write_all(&ping(2, &unknown)).unwrap();
    assert_eq!(
        read_reply(&mut peer).expect("the message with the unknown field is answered"),
        7_u32.to_le_bytes()
    );
    peer.write_all(&ping(3, &[])).unwrap();
    assert_eq!(
        read_reply(&mut peer).expect("the connection still answers"),
        7_u32.to_le_bytes()
    );

    drop(done);
    server.join().unwrap();
}
