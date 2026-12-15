//! A TCP forwarder between a worker and the server that can cut, block and mute the link.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct State {
    /// Bumped by `cut`; every connection of an older generation closes.
    generation: watch::Sender<u64>,
    accepting: AtomicBool,
    connections: AtomicUsize,
    mute_upstream: AtomicBool,
    mute_downstream: AtomicBool,
}

/// Sits at `addr`; point the worker at it instead of the server.
pub struct Proxy {
    pub addr: SocketAddr,
    state: Arc<State>,
}

impl Proxy {
    pub async fn start(target: SocketAddr) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State {
            generation: watch::Sender::new(0),
            accepting: AtomicBool::new(true),
            connections: AtomicUsize::new(0),
            mute_upstream: AtomicBool::new(false),
            mute_downstream: AtomicBool::new(false),
        });
        let accept_state = state.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                if !accept_state.accepting.load(Ordering::SeqCst) {
                    continue; // dropping the socket refuses the connection
                }
                accept_state.connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(forward(client, target, accept_state.clone()));
            }
        });
        Proxy { addr, state }
    }

    /// How many connections were forwarded so far.
    pub fn connections(&self) -> usize {
        self.state.connections.load(Ordering::SeqCst)
    }

    /// Closes every open connection; new ones are still accepted.
    pub fn cut(&self) {
        self.state
            .generation
            .send_modify(|generation| *generation += 1);
    }

    /// While false, new connections are closed immediately.
    pub fn accept(&self, accepting: bool) {
        self.state.accepting.store(accepting, Ordering::SeqCst);
    }

    /// While true, bytes from the worker to the server are discarded.
    pub fn mute_upstream(&self, muted: bool) {
        self.state.mute_upstream.store(muted, Ordering::SeqCst);
    }

    /// While true, bytes from the server to the worker are discarded.
    pub fn mute_downstream(&self, muted: bool) {
        self.state.mute_downstream.store(muted, Ordering::SeqCst);
    }
}

async fn forward(client: TcpStream, target: SocketAddr, state: Arc<State>) {
    let Ok(server) = TcpStream::connect(target).await else {
        return;
    };
    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = server.into_split();
    let mut changed = state.generation.subscribe();
    let up = pump(client_read, server_write, &state, true);
    let down = pump(server_read, client_write, &state, false);
    tokio::select! {
        _ = up => {}
        _ = down => {}
        _ = changed.changed() => {}
    }
}

async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    state: &State,
    upstream: bool,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let Ok(read) = from.read(&mut buffer).await else {
            return;
        };
        if read == 0 {
            return;
        }
        let muted = if upstream {
            state.mute_upstream.load(Ordering::SeqCst)
        } else {
            state.mute_downstream.load(Ordering::SeqCst)
        };
        if !muted && to.write_all(&buffer[..read]).await.is_err() {
            return;
        }
    }
}
