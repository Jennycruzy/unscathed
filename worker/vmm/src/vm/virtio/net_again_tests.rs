//! Frames the host gives to a tap, kept and given once more.

use std::io::Read;
use std::time::{Duration, Instant};

use super::super::net::tests::Tap;
use super::super::tap;
use super::*;

/// An EtherType for experiments (RFC 5342): the host sends none by itself.
const OURS: [u8; 2] = [0x88, 0xb5];

/// A socket that sends whole frames out of `tap`, as the host does: seen by the
/// packet sockets on it.
fn host(tap: &str) -> OwnedFd {
    let name = std::ffi::CString::new(tap).expect("a name");
    // SAFETY: neither call keeps its pointers, which outlive them.
    unsafe {
        let socket = answered(libc::socket(libc::AF_PACKET, libc::SOCK_RAW, 0)).expect("a socket");
        let socket = OwnedFd::from_raw_fd(socket);
        let mut at: libc::sockaddr_ll = std::mem::zeroed();
        at.sll_family = libc::AF_PACKET as u16;
        at.sll_ifindex = libc::if_nametoindex(name.as_ptr()) as i32;
        let len = size_of_val(&at) as u32;
        answered(libc::bind(socket.as_raw_fd(), (&raw const at).cast(), len)).expect("bound");
        socket
    }
}

fn sends(host: &OwnedFd, byte: u8) {
    let mut frame = [byte; 60];
    frame[..12].fill(0xff);
    frame[12..14].copy_from_slice(&OURS);
    // SAFETY: the frame is valid for its length.
    let sent = unsafe { libc::send(host.as_raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
    assert_eq!(sent, 60);
}

/// The last byte of each of our frames that the machine's end of the tap is
/// given, until `count` came or for a while.
fn given(tap: &mut std::fs::File, count: usize) -> Vec<u8> {
    let header = usize::try_from(tap::HEADER).expect("a length");
    let (mut frame, mut came) = ([0; 2048], Vec::new());
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(200) || came.len() < count {
        assert!(began.elapsed() < Duration::from_secs(5), "only {came:?}");
        match tap.read(&mut frame) {
            Ok(len) if frame[header + 12..header + 14] == OURS => came.push(frame[len - 1]),
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    came
}

#[test]
#[ignore = "makes a tap: needs root"]
fn what_came_since_the_safe_step_is_given_again_in_its_order_and_nothing_else() {
    let made = Tap::new("a");
    let mut queues = tap::Queues::open(&made.0, 1).expect("the tap");
    let tap = &mut queues.0[0];
    let again = Again::new(tap).expect("what comes is kept");
    let host = host(&made.0);

    sends(&host, 1);
    again.cut(1, 0);
    sends(&host, 2);
    again.cut(2, 1);
    sends(&host, 3);
    assert_eq!(given(tap, 3), [1, 2, 3], "all come as ever");

    // Back to step 1, with step 2 cut and not safe.
    again.give(1);
    assert_eq!(given(tap, 2), [2, 3]);
    // What is given again is lost again with the step it is now of.
    sends(&host, 4);
    again.give(1);
    assert_eq!(given(tap, 3), [4, 2, 3, 4]);

    // Once its step is safe, a frame is never given again.
    again.cut(2, 1);
    again.cut(3, 2);
    again.give(2);
    assert!(given(tap, 0).is_empty());
}
