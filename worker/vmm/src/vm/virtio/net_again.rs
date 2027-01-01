//! What a healed machine was sent, kept until the step it came in is safe, so
//! that a machine that goes back is sent it again.
//!
//! Frames come to the machine through vhost-net, past the vmm. A packet socket
//! on the tap sees each as the host gives it to the tap, with its virtio-net
//! header, and keeps it in the kernel until the next cut. They are then of that
//! step. What a machine that went back had been given since its safe step goes
//! to the tap once more, in the order it came.
//!
//! A frame may so come twice: one given to the tap just as a step is cut counts
//! as of the next. A wire does that too, and what runs over one takes it. Lost
//! instead, a peer would send it again only after a time that it doubles with
//! each loss.

use std::collections::VecDeque;
use std::io::Error;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, PoisonError};

/// The most kept of a net; what comes after is not, and is lost with its step
/// as on a wire.
const MOST: usize = 64 << 20;
/// The longest frame with its header: one the tap's device cuts up.
const LONGEST: usize = 80 << 10;

struct Came {
    /// The step it came in: in no earlier one.
    step: u64,
    bytes: Box<[u8]>,
}

#[derive(Default)]
struct Kept {
    frames: VecDeque<Came>,
    bytes: usize,
}

/// What came for one net of a machine.
pub struct Again {
    socket: OwnedFd,
    kept: Mutex<Kept>,
}

fn answered(answer: libc::c_int) -> Result<libc::c_int, Error> {
    match answer {
        -1 => Err(Error::last_os_error()),
        answer => Ok(answer),
    }
}

fn set<T>(socket: &OwnedFd, level: i32, name: i32, value: &T) -> Result<(), Error> {
    let len = u32::try_from(size_of::<T>()).expect("an option is short");
    // SAFETY: value is valid for the len bytes the kernel reads of it.
    answered(unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            std::ptr::from_ref(value).cast(),
            len,
        )
    })
    .map(drop)
}

impl Again {
    /// Keeps what is given from here on to the device `tap` is a queue of.
    /// Needs CAP_NET_RAW in the tap's network namespace, which has to be ours.
    pub fn new(tap: &impl AsRawFd) -> Result<Self, Error> {
        // SAFETY: an ifreq is plain data, for which zeros are valid.
        let mut named: libc::ifreq = unsafe { std::mem::zeroed() };
        // SAFETY: named is a valid ifreq that outlives the call.
        answered(unsafe { libc::ioctl(tap.as_raw_fd(), libc::TUNGETIFF as _, &raw mut named) })?;
        // SAFETY: the kernel ended the name with a zero.
        let index = unsafe { libc::if_nametoindex(named.ifr_name.as_ptr()) };
        if index == 0 {
            return Err(Error::last_os_error());
        }
        let index = i32::try_from(index).map_err(Error::other)?;
        // Of no protocol: it is given nothing before it is bound.
        // SAFETY: the call takes no pointers.
        let socket = answered(unsafe {
            libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        })?;
        // SAFETY: the descriptor was just made, and is nobody else's.
        let socket = unsafe { OwnedFd::from_raw_fd(socket) };
        // Only what goes to the machine: the kind of a packet is a word past
        // the packet's own, which a filter reads at an offset set apart.
        let kind = u32::from_ne_bytes((libc::SKF_AD_OFF + libc::SKF_AD_PKTTYPE).to_ne_bytes());
        let mut filter = [
            filter(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, kind),
            filter(
                libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
                1,
                u32::from(libc::PACKET_OUTGOING),
            ),
            filter(libc::BPF_RET | libc::BPF_K, 0, u32::MAX),
            filter(libc::BPF_RET | libc::BPF_K, 0, 0),
        ];
        let program = libc::sock_fprog {
            len: 4,
            filter: filter.as_mut_ptr(),
        };
        set(&socket, libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &program)?;
        set(&socket, libc::SOL_PACKET, libc::PACKET_VNET_HDR, &1_i32)?;
        // Straight to the tap: what the node has attached to it has seen it.
        set(&socket, libc::SOL_PACKET, libc::PACKET_QDISC_BYPASS, &1_i32)?;
        let most = i32::try_from(MOST).expect("it is less");
        set(&socket, libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, &most)?;
        // SAFETY: a sockaddr_ll is plain data, for which zeros are valid.
        let mut at: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        at.sll_family = u16::try_from(libc::AF_PACKET).expect("a short number");
        at.sll_protocol = u16::try_from(libc::ETH_P_ALL)
            .expect("a short number")
            .to_be();
        at.sll_ifindex = index;
        let len = u32::try_from(size_of_val(&at)).expect("an address is short");
        // SAFETY: at is a valid address of len bytes that outlives the call.
        answered(unsafe { libc::bind(socket.as_raw_fd(), (&raw const at).cast(), len) })?;
        Ok(Self {
            socket,
            kept: Mutex::default(),
        })
    }

    /// Step `step` is about to be cut, and `safe` is the last that is: what
    /// came since the last cut is of `step`, and what came up to `safe` the
    /// machine has for good.
    pub fn cut(&self, step: u64, safe: u64) {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        while kept.frames.front().is_some_and(|came| came.step <= safe) {
            let gone = kept.frames.pop_front().map_or(0, |came| came.bytes.len());
            kept.bytes -= gone;
        }
        self.take(&mut kept, step);
    }

    /// Takes what the socket has as of step `step`.
    fn take(&self, kept: &mut Kept, step: u64) {
        let mut buffer = vec![0_u8; LONGEST];
        loop {
            // SAFETY: buffer is valid for the bytes the kernel may write.
            let len = unsafe {
                libc::recv(
                    self.socket.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    libc::MSG_TRUNC,
                )
            };
            let Ok(len) = usize::try_from(len) else {
                // Nothing more; or the tap is gone, and with it the machine's
                // net.
                return;
            };
            if len <= buffer.len() && kept.bytes + len <= MOST {
                kept.bytes += len;
                kept.frames.push_back(Came {
                    step,
                    bytes: buffer[..len].into(),
                });
            }
        }
    }

    /// Gives the machine, which went back to step `safe`, all again that came
    /// since: it is of the next step now. Answers how many frames.
    pub fn give(&self, safe: u64) -> usize {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        self.take(&mut kept, safe + 1);
        let mut given = 0;
        for came in kept.frames.iter_mut().filter(|came| came.step > safe) {
            came.step = safe + 1;
            // SAFETY: the frame is valid for the bytes the kernel reads.
            let sent = unsafe {
                libc::send(
                    self.socket.as_raw_fd(),
                    came.bytes.as_ptr().cast(),
                    came.bytes.len(),
                    0,
                )
            };
            // One the tap has no room for is lost, as on a wire.
            given += usize::from(sent >= 0);
        }
        given
    }
}

fn filter(code: u32, otherwise: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: u16::try_from(code).expect("a filter's code is short"),
        jt: 0,
        jf: otherwise,
        k,
    }
}

#[cfg(test)]
#[path = "net_again_tests.rs"]
mod tests;
