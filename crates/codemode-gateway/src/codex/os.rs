//! The Windows socket calls that neither std nor tokio has.
#![allow(unsafe_code)]

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::windows::io::AsRawSocket;
use std::path::Path;

use tokio::net::{TcpListener, TcpSocket};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows::Win32::Networking::WinSock::{
    ADDRESS_FAMILY, AF_INET, AF_UNIX, SO_EXCLUSIVEADDRUSE, SOCK_STREAM, SOCKADDR_UN, SOCKET,
    SOL_SOCKET, WSACleanup, WSADATA, WSAStartup, closesocket, connect, setsockopt, socket,
};

/// A loopback port that no other process can share, whatever options it sets.
pub fn listen() -> io::Result<(TcpListener, SocketAddr)> {
    let socket = TcpSocket::new_v4()?;
    // SAFETY: the socket is open for the call and the option is a 4-byte flag.
    let set = unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            Some(&1_i32.to_ne_bytes()),
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let listener = socket.listen(16)?;
    let address = listener.local_addr()?;
    Ok((listener, address))
}

/// The process that owns the client's end of a loopback connection.
pub fn owner(client: SocketAddr, server: SocketAddr) -> Option<u32> {
    let (SocketAddr::V4(client), SocketAddr::V4(server)) = (client, server) else {
        return None;
    };
    let mut size = 0;
    // The table can grow between the call that measures it and the one that reads it.
    for _ in 0..8 {
        let mut table = vec![0_u32; (size as usize).div_ceil(4)];
        // SAFETY: the buffer is writable, 4-byte aligned and at least `size` bytes long.
        let result = unsafe {
            GetExtendedTcpTable(
                (size > 0).then(|| table.as_mut_ptr().cast()),
                &mut size,
                false,
                u32::from(AF_INET.0),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match result {
            0 => return row(&table, client, server),
            // ERROR_INSUFFICIENT_BUFFER: `size` now says how much is needed.
            122 => size += 1024,
            _ => return None,
        }
    }
    None
}

/// The table is a count and then rows of six numbers: state, local address and port, remote address and port, process.
fn row(table: &[u32], client: SocketAddrV4, server: SocketAddrV4) -> Option<u32> {
    let (count, rows) = table.split_first()?;
    let end = |address: SocketAddrV4| {
        (
            u32::from_ne_bytes(address.ip().octets()),
            u32::from(address.port().to_be()),
        )
    };
    rows.as_chunks::<6>()
        .0
        .iter()
        .take(*count as usize)
        .find(|row| {
            (row[1], row[2] & 0xFFFF) == end(client) && (row[3], row[4] & 0xFFFF) == end(server)
        })
        .map(|row| row[5])
}

/// Whether a server listens on the Unix socket at `path`; None when that cannot be told, as with a path too long for one.
pub fn answers(path: &Path) -> Option<bool> {
    let mut address = SOCKADDR_UN {
        sun_family: ADDRESS_FAMILY(AF_UNIX),
        ..Default::default()
    };
    let bytes = path.to_str()?.as_bytes();
    // The last byte stays 0.
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() {
        return None;
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = from.cast_signed();
    }
    // SAFETY: each successful WSAStartup is paired with one WSACleanup, the socket is closed once, and the address is a
    // whole SOCKADDR_UN that outlives the call.
    unsafe {
        if WSAStartup(0x0202, &mut WSADATA::default()) != 0 {
            return None;
        }
        let answered = socket(i32::from(AF_UNIX), SOCK_STREAM, 0).ok().map(|s| {
            let size = size_of::<SOCKADDR_UN>() as i32;
            let connected = connect(s, (&raw const address).cast(), size) == 0;
            closesocket(s);
            connected
        });
        WSACleanup();
        answered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn the_port_is_ours_alone_and_a_connections_owner_is_known() {
        let (listener, address) = listen().unwrap();
        assert!(address.ip().is_loopback());
        let other = TcpSocket::new_v4().unwrap();
        other.set_reuseaddr(true).unwrap();
        assert!(other.bind(address).is_err(), "the port was shared");
        let ours = TcpStream::connect(address).await.unwrap();
        let (_theirs, from) = listener.accept().await.unwrap();
        assert_eq!(from, ours.local_addr().unwrap());
        assert_eq!(owner(from, address), Some(std::process::id()));
        let nobody = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
        assert_eq!(owner(nobody, address), None);
    }

    #[test]
    fn a_path_without_a_server_does_not_answer() {
        let missing = std::env::temp_dir().join("codemode-no-such.sock");
        assert_eq!(answers(&missing), Some(false));
        assert_eq!(answers(Path::new(&"x".repeat(200))), None);
    }
}
