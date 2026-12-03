//! Thin client for the Python `keys_relay.py` control socket.
//!
//! Protocol (line-delimited JSON):
//!   bench -> relay : {"cmd":"press","gpio":19} / {"cmd":"release","gpio":19}
//!   relay -> bench : {"type":"hello","switches":[...]}
//!                    {"type":"serial","line":"..."}
//!
//! A background thread owns the read half and pushes updates into shared
//! state; the UI thread sends commands through the write half.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;

use serde::Deserialize;

const MAX_LOG_LINES: usize = 2000;

#[derive(Clone, Debug, Deserialize)]
pub struct Switch {
    pub switch_index: u32,
    pub gpio: u32,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub coord: Vec<i64>,
}

#[derive(Default)]
pub struct Shared {
    pub connected: bool,
    pub error: Option<String>,
    pub switches: Vec<Switch>,
    pub log: VecDeque<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Incoming {
    #[serde(rename = "hello")]
    Hello { switches: Vec<Switch> },
    #[serde(rename = "serial")]
    Serial { line: String },
}

pub struct RelayClient {
    write: Mutex<TcpStream>,
    pub shared: Arc<Mutex<Shared>>,
}

impl RelayClient {
    /// Connect to the relay control socket and start the reader thread.
    pub fn connect(addr: &str) -> std::io::Result<Arc<RelayClient>> {
        let stream = TcpStream::connect(addr)?;
        let read_half = stream.try_clone()?;
        let shared = Arc::new(Mutex::new(Shared {
            connected: true,
            ..Default::default()
        }));

        let client = Arc::new(RelayClient {
            write: Mutex::new(stream),
            shared: shared.clone(),
        });

        thread::spawn(move || {
            let reader = BufReader::new(read_half);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Incoming>(&line) {
                    Ok(Incoming::Hello { switches }) => {
                        let mut s = shared.lock().unwrap();
                        s.switches = switches;
                    }
                    Ok(Incoming::Serial { line }) => {
                        let mut s = shared.lock().unwrap();
                        s.log.push_back(line);
                        while s.log.len() > MAX_LOG_LINES {
                            s.log.pop_front();
                        }
                    }
                    Err(_) => { /* ignore unknown frames */ }
                }
            }
            let mut s = shared.lock().unwrap();
            s.connected = false;
            s.error.get_or_insert_with(|| "relay disconnected".to_string());
        });

        Ok(client)
    }

    fn send(&self, cmd: &str, gpio: u32) {
        let msg = format!("{{\"cmd\":\"{cmd}\",\"gpio\":{gpio}}}\n");
        if let Ok(mut w) = self.write.lock() {
            if w.write_all(msg.as_bytes()).is_err() {
                if let Ok(mut s) = self.shared.lock() {
                    s.connected = false;
                    s.error.get_or_insert_with(|| "write failed".to_string());
                }
            }
        }
    }

    pub fn press(&self, gpio: u32) {
        self.send("press", gpio);
    }

    pub fn release(&self, gpio: u32) {
        self.send("release", gpio);
    }
}
