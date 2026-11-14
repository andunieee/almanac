//! Makes the server an iroh peer: devices sync programs with it by the hash of their module,
//! using the program's API key as the token. The server offers nothing unasked: its catalog is
//! empty, so peers only sync the programs they have a key for.

use std::sync::Arc;

use iroh::PublicKey;
use ribolita::{MdbxStore, ProgramHash};
use ribolita_node::{
    SharedEnv,
    net::{self, ProgramInfo},
};

use crate::{api::AppState, programs};

pub(crate) struct ServerHost(pub(crate) Arc<AppState>);

impl net::Host for ServerHost {
    type Store = MdbxStore;

    fn catalog(&self, _: &PublicKey) -> Vec<ProgramInfo> {
        Vec::new()
    }

    fn env(&self, program: &ProgramHash) -> Result<SharedEnv<MdbxStore>, String> {
        let id = self.0.program_by_hash(program).map_err(|e| e.to_string())?;
        self.0.env(&id).map_err(|err| err.to_string())
    }

    fn wasm(&self, program: &ProgramHash) -> Result<Vec<u8>, String> {
        let id = self.0.program_by_hash(program).map_err(|e| e.to_string())?;
        let program = programs::load_program(&self.0.data_dir, &id).map_err(|e| e.to_string())?;
        std::fs::read(&program.wasm_path).map_err(|e| e.to_string())
    }

    fn authorize(
        &self,
        program: &ProgramHash,
        _: &PublicKey,
        token: Option<&str>,
    ) -> Result<(), String> {
        let id = self.0.program_by_hash(program).map_err(|e| e.to_string())?;
        let expected = programs::load_api_key_for_program(&self.0.data_dir, &id)
            .map_err(|err| err.to_string())?;
        match token {
            Some(token) if crate::api::constant_time_eq(token.as_bytes(), expected.as_bytes()) => {
                Ok(())
            }
            _ => Err("a valid api key is required as the token".into()),
        }
    }
}

/// Starts the node and logs what it does.
pub(crate) fn spawn(state: Arc<AppState>, secret: iroh::SecretKey) {
    // servers are reached over the internet: there's nothing around them to find
    let options = net::Options {
        mdns: false,
        ble: false,
    };
    let (handle, events) = net::spawn(ServerHost(state.clone()), secret, options);
    state.node.set(handle.cmd_tx).ok();
    std::thread::spawn(move || {
        for event in events {
            match event {
                net::Event::PeerConnected(peer) => println!("peer connected: {peer}"),
                net::Event::PeerDisconnected(peer) => println!("peer disconnected: {peer}"),
                net::Event::Synced {
                    peer,
                    program,
                    received,
                    sent,
                    report,
                } => {
                    println!(
                        "synced {} with {peer}: {received} in, {sent} out",
                        program.short()
                    );
                    for (id, err) in report.failed {
                        println!("  entry {id} was rejected: {err}");
                    }
                }
                net::Event::Error(err) => eprintln!("sync: {err}"),
                _ => {}
            }
        }
    });
}
