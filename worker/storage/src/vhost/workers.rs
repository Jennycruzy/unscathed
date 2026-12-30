use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

type Work = Box<dyn FnOnce() + Send>;

pub struct Workers {
    send: Option<Sender<Work>>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    pub fn new(count: usize) -> std::io::Result<Self> {
        let (send, receive) = channel::<Work>();
        let receive = Arc::new(Mutex::new(receive));
        let threads = (0..count)
            .map(|_| {
                let receive = receive.clone();
                std::thread::Builder::new()
                    .name("virtax-blk-io".into())
                    .spawn(move || work(&receive))
            })
            .collect::<std::io::Result<_>>()?;
        Ok(Self {
            send: Some(send),
            threads,
        })
    }

    pub fn run(&self, work: impl FnOnce() + Send + 'static) {
        if let Some(send) = &self.send
            && let Err(refused) = send.send(Box::new(work))
        {
            (refused.0)();
        }
    }
}

fn work(receive: &Mutex<Receiver<Work>>) {
    loop {
        let next = receive
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        match next {
            Ok(work) => work(),
            Err(_) => return,
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.send = None;
        // Its last holder may be a request a worker has just answered: that
        // worker ends by itself, as none can wait for its own end.
        let own = std::thread::current().id();
        for thread in self.threads.drain(..) {
            if thread.thread().id() != own {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session's workers go with whatever of it is let go of last, which
    /// may be a request one of them carries out.
    #[test]
    fn workers_let_go_of_by_one_of_them_end_without_waiting_for_it() {
        let workers = Arc::new(Workers::new(2).unwrap());
        let (let_go, wait) = channel::<()>();
        let (said, ended) = channel();
        let last = workers.clone();
        workers.run(move || {
            wait.recv().unwrap();
            let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(last)));
            said.send(dropped.is_ok()).unwrap();
        });
        drop(workers);
        let_go.send(()).unwrap();
        assert!(ended.recv().unwrap(), "a worker waited for its own end");
    }
}
