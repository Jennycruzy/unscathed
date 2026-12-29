use aya_ebpf::programs::TcContext;
use virtax_network_maps::{
    Address, Config, Hardware, MOST_BLOCKS, Net, Public, flags, hardware, place, wrapped,
};

use crate::decision::{Outcome, Reason};
use crate::flow::{End, Flow, Point, back, flow_key, readdress};
use crate::{maps, wrap};

enum Place {
    Here { ifindex: u32 },
    There { worker: Address },
}

impl Place {
    fn of(net: &Net) -> Option<Self> {
        match net.kind {
            place::HERE => Some(Self::Here { ifindex: net.place }),
            place::THERE => Some(Self::There {
                worker: net.place.to_ne_bytes(),
            }),
            _ => None,
        }
    }
}

pub fn at_the_edge(ctx: &TcContext, config: &Config) -> i32 {
    decide(ctx, config).conclude(config)
}

fn decide(ctx: &TcContext, config: &Config) -> Outcome {
    let Some(flow) = Flow::read(ctx) else {
        return Outcome::pass();
    };
    let port = flow.key(End::Destination);
    let Some(public) = maps::public(&port) else {
        return Outcome::pass();
    };
    // A frame the flow was read from holds its sender: one that cannot be
    // read is no machine's.
    let sent_by = ctx.load::<Hardware>(ETHERNET_SOURCE).unwrap_or_default();
    if !allowed(public, flow.source.address, config, sent_by) {
        return Outcome::drop(Reason::Blocked);
    }
    let machine = Point {
        address: public.address,
        port: public.port,
    };
    let Some(place) = maps::net(machine.address).as_ref().and_then(Place::of) else {
        return Outcome::drop(Reason::NoRoute);
    };
    if let Some(cap) = maps::segment(&port)
        && flow.cap_segment(ctx, cap).is_err()
    {
        return Outcome::drop(Reason::Rewriting);
    }
    if flow.rewrite(ctx, End::Destination, machine).is_err() {
        return Outcome::drop(Reason::Rewriting);
    }
    let source = match place {
        Place::Here { .. } => config.gateway,
        Place::There { .. } => config.this,
    };
    if readdress(ctx, hardware(machine.address), hardware(source)).is_err() {
        return Outcome::drop(Reason::Rewriting);
    }
    let entered = flow_key(machine, flow.source, flow.transport);
    maps::entered(&entered, back(flow.destination));
    match place {
        Place::Here { ifindex } => {
            maps::through(&entered, config.underlay);
            maps::seen(machine.address);
            Outcome::redirect(ifindex, machine.address)
        }
        Place::There { worker } => {
            let answers = (maps::from_worker(&port) && wrap::fits(flow.length, config))
                .then(|| back(flow.destination));
            Outcome::wrap(ctx, config, worker, wrapped::PUBLIC, answers)
        }
    }
}

/// Where a frame's own sender stands in it.
const ETHERNET_SOURCE: usize = 6;

/// Whether the port's `from` lets `source` in. An entry inside the cluster's
/// machines' block lets in a machine's call alone: one a worker handed across
/// on a single node, its frame still the machine's own (`sent_by`), and never
/// a packet from outside bearing such an address. On a cluster of several
/// nodes a machine's call arrives under its worker's address: no such entry
/// is given to the programs, and one that were would let nothing in.
fn allowed(public: &Public, source: Address, config: &Config, sent_by: Hardware) -> bool {
    if public.everyone != 0 {
        return true;
    }
    let machines = u32::from_ne_bytes(config.mask);
    let block_of_machines = u32::from_ne_bytes(config.gateway) & machines;
    let a_machine = config.flags & flags::SINGLE_NODE != 0 && sent_by == hardware(source);
    let source = u32::from_ne_bytes(source);
    let count = usize::from(public.count);
    let mut at = 0;
    while at < MOST_BLOCKS && at < count {
        let block = &public.from[at];
        let mask = u32::from_ne_bytes(block.mask);
        let address = u32::from_ne_bytes(block.address);
        let of_machines = mask & machines == machines && address & machines == block_of_machines;
        if (source ^ address) & mask == 0 && (a_machine || !of_machines) {
            return true;
        }
        at += 1;
    }
    false
}
