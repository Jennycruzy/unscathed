//! The sign-ins and pairings that need no proof, counted also by the
//! caller's address: this control node lets at most [`AT_ONCE`] of one
//! address be in progress at once that it began.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use tonic::Status;

/// How many of one address are in progress at once that this node began,
/// of one kind.
pub const AT_ONCE: usize = 32;

/// How many addresses are kept before every one is looked at again, so that
/// addresses that never come back are let go.
const KEPT_AT_MOST: usize = 2 * virtax_cluster::apply::WAITING_AT_MOST;

/// A caller as it is counted: an IPv4 address, or an IPv6 address's /64.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Caller {
    V4([u8; 4]),
    V6([u8; 8]),
}

impl Caller {
    pub fn of(address: IpAddr) -> Self {
        match address.to_canonical() {
            IpAddr::V4(address) => Self::V4(address.octets()),
            IpAddr::V6(address) => {
                let [a, b, c, d, e, f, g, h, ..] = address.octets();
                Self::V6([a, b, c, d, e, f, g, h])
            }
        }
    }
}

/// The call's header that names the browser a console asks for.
pub const BROWSER: &str = "virtax-browser";

/// The call's header that carries what the console, a node of the cluster,
/// says of [`BROWSER`]: a [`virtax_cluster::proof::Vouch`], in base64.
pub const BROWSER_VOUCH: &str = "virtax-browser-vouch";

/// The browser a console asks for, when what it says of it holds.
pub fn browser(
    metadata: &tonic::metadata::MetadataMap,
    vouch: &virtax_cluster::proof::Vouch,
    now: std::time::SystemTime,
) -> Option<IpAddr> {
    use base64::Engine as _;
    let browser: IpAddr = metadata.get(BROWSER)?.to_str().ok()?.parse().ok()?;
    let said = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(metadata.get(BROWSER_VOUCH)?.as_bytes())
        .ok()?;
    vouch
        .holds(
            &virtax_cluster::proof::Vouched::Browser(browser),
            &said,
            now,
        )
        .then_some(browser)
}

/// The caller of `request` as it is counted: the browser a console vouched
/// for; or, by the fourteenth rules or newer (`carried`), the caller of the
/// connection, an ingress node's own vouched for, unless it is a node of the
/// cluster (`node`). None when its caller cannot be known so: before the
/// fourteenth rules an ingress node's copy cannot be told from a caller of
/// its own, and a node asks for others.
pub fn caller<T>(
    request: &tonic::Request<T>,
    vouch: &virtax_cluster::proof::Vouch,
    carried: bool,
    node: impl Fn(IpAddr) -> bool,
) -> Option<Caller> {
    if let Some(browser) = browser(request.metadata(), vouch, std::time::SystemTime::now()) {
        return Some(Caller::of(browser));
    }
    let peer = request.remote_addr()?.ip().to_canonical();
    (carried && !node(peer)).then(|| Caller::of(peer))
}

#[derive(Default)]
struct Of {
    asking: usize,
    begun: Vec<String>,
}

/// What this node began of one kind, by caller.
pub struct Begun {
    by: Mutex<Option<HashMap<Caller, Of>>>,
}

impl Begun {
    pub const fn new() -> Self {
        Self {
            by: Mutex::new(None),
        }
    }

    /// A turn for `caller` to begin one more, or [`super::access`]'s
    /// TooManyWaiting when [`AT_ONCE`] of it are in progress or being
    /// begun. `held` says whether a begun one is still in the cluster's
    /// state and its time not up.
    pub fn hold(
        &'static self,
        caller: Caller,
        held: impl Fn(&str) -> bool,
        refused: impl FnOnce() -> Status,
    ) -> Result<Hold, Status> {
        let mut by = self
            .by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let by = by.get_or_insert_with(HashMap::new);
        if by.len() >= KEPT_AT_MOST {
            by.values_mut()
                .for_each(|of| of.begun.retain(|id| held(id)));
            by.retain(|_, of| of.asking > 0 || !of.begun.is_empty());
        }
        let of = by.entry(caller).or_default();
        of.begun.retain(|id| held(id));
        if of.asking + of.begun.len() >= AT_ONCE {
            return Err(refused());
        }
        of.asking += 1;
        Ok(Hold {
            begun: self,
            caller,
            done: false,
        })
    }
}

/// One caller's turn to begin one, let go however it ends.
pub struct Hold {
    begun: &'static Begun,
    caller: Caller,
    done: bool,
}

impl Hold {
    /// The one begun is `id`: it counts while it is held.
    pub fn begun(mut self, id: String) {
        self.done = true;
        self.with(|of| {
            of.asking = of.asking.saturating_sub(1);
            of.begun.push(id);
        });
    }

    fn with(&self, change: impl FnOnce(&mut Of)) {
        let mut by = self
            .begun
            .by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(by) = by.as_mut() else { return };
        if let Some(of) = by.get_mut(&self.caller) {
            change(of);
            if of.asking == 0 && of.begun.is_empty() {
                by.remove(&self.caller);
            }
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if !self.done {
            self.with(|of| of.asking = of.asking.saturating_sub(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused() -> Status {
        Status::resource_exhausted("too many")
    }

    #[test]
    fn one_address_begins_at_most_32_and_another_its_own() {
        static BEGUN: Begun = Begun::new();
        let one = Caller::of("203.0.113.9".parse().unwrap());
        for n in 0..AT_ONCE {
            BEGUN
                .hold(one, |_| true, refused)
                .unwrap()
                .begun(format!("a{n}"));
        }
        assert!(BEGUN.hold(one, |_| true, refused).is_err());
        let other = Caller::of("203.0.113.10".parse().unwrap());
        assert!(BEGUN.hold(other, |_| true, refused).is_ok());
    }

    #[test]
    fn one_that_ends_counts_no_more() {
        static BEGUN: Begun = Begun::new();
        let one = Caller::of("203.0.113.9".parse().unwrap());
        for n in 0..AT_ONCE {
            BEGUN
                .hold(one, |_| true, refused)
                .unwrap()
                .begun(format!("a{n}"));
        }
        assert!(BEGUN.hold(one, |id| id != "a7", refused).is_ok());
    }

    #[test]
    fn one_being_begun_counts_until_it_is_let_go() {
        static BEGUN: Begun = Begun::new();
        let one = Caller::of("203.0.113.9".parse().unwrap());
        let holds: Vec<Hold> = (0..AT_ONCE)
            .map(|_| BEGUN.hold(one, |_| true, refused).unwrap())
            .collect();
        assert!(BEGUN.hold(one, |_| true, refused).is_err());
        drop(holds);
        assert!(BEGUN.hold(one, |_| true, refused).is_ok());
    }

    #[test]
    fn an_ipv6_64_is_one_caller_and_a_mapped_ipv4_is_its_ipv4() {
        let a = Caller::of("2001:db8:1:2:aaaa::1".parse().unwrap());
        let b = Caller::of("2001:db8:1:2:bbbb::9".parse().unwrap());
        let c = Caller::of("2001:db8:1:3::1".parse().unwrap());
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(
            Caller::of("::ffff:203.0.113.9".parse().unwrap()),
            Caller::of("203.0.113.9".parse().unwrap())
        );
    }

    #[test]
    fn addresses_that_never_come_back_are_let_go() {
        static BEGUN: Begun = Begun::new();
        for n in 0..=KEPT_AT_MOST as u32 {
            let caller = Caller::of(IpAddr::V4(n.to_be_bytes().into()));
            BEGUN
                .hold(caller, |_| false, refused)
                .unwrap()
                .begun(format!("a{n}"));
        }
        let kept = BEGUN.by.lock().unwrap().as_ref().map_or(0, HashMap::len);
        assert!(kept <= 2, "{kept} kept");
    }

    fn asked(from: &str, browser: Option<(&str, Vec<u8>)>) -> tonic::Request<()> {
        let mut request = tonic::Request::new(());
        request
            .extensions_mut()
            .insert(tonic::transport::server::TcpConnectInfo {
                local_addr: None,
                remote_addr: Some(from.parse().expect("an address")),
            });
        if let Some((browser, said)) = browser {
            use base64::Engine as _;
            let said = base64::engine::general_purpose::STANDARD_NO_PAD.encode(said);
            request
                .metadata_mut()
                .insert(BROWSER, browser.parse().expect("a header"));
            request
                .metadata_mut()
                .insert(BROWSER_VOUCH, said.parse().expect("a header"));
        }
        request
    }

    #[test]
    fn a_caller_is_the_browser_vouched_for_else_from_rules_14_the_connection_s_unless_a_node() {
        let key: virtax_cluster::configuration::NodeKey = toml::Value::String("node".to_owned())
            .try_into()
            .expect("a key");
        let vouch = virtax_cluster::proof::Vouch::new(&key);
        let node =
            |address: IpAddr| address == "198.51.100.1".parse::<IpAddr>().expect("an address");
        let one = Caller::of("203.0.113.9".parse().expect("an address"));
        let browser = "192.0.2.7".parse().expect("an address");
        let said = vouch
            .of(
                &virtax_cluster::proof::Vouched::Browser(browser),
                std::time::SystemTime::now(),
            )
            .to_vec();

        assert_eq!(
            caller(&asked("203.0.113.9:1", None), &vouch, true, node),
            Some(one)
        );
        assert_eq!(
            caller(&asked("203.0.113.9:1", None), &vouch, false, node),
            None
        );
        assert_eq!(
            caller(&asked("198.51.100.1:1", None), &vouch, true, node),
            None
        );
        for carried in [true, false] {
            assert_eq!(
                caller(
                    &asked("198.51.100.1:1", Some(("192.0.2.7", said.clone()))),
                    &vouch,
                    carried,
                    node
                ),
                Some(Caller::of(browser))
            );
        }
        assert_eq!(
            caller(
                &asked("203.0.113.9:1", Some(("192.0.2.8", said.clone()))),
                &vouch,
                true,
                node
            ),
            Some(one),
            "a vouch for another browser names none"
        );
        assert_eq!(
            caller(
                &asked("198.51.100.1:1", Some(("192.0.2.7", vec![0; 40]))),
                &vouch,
                true,
                node
            ),
            None
        );
    }
}
