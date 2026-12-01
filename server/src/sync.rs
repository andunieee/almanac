//! Makes the server an iroh peer: devices sync programs with it using the program's API key as
//! the token. The key says which program it is: devices that have it as another program (with
//! another id) sync with it all the same. The server offers nothing unasked: its catalog is
//! empty, so peers only sync the programs they have a key for.

use std::sync::Arc;

use iroh::PublicKey;
use ribolita::{MdbxStore, ProgramId};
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

    fn env(&self, program: &ProgramId) -> Result<SharedEnv<MdbxStore>, String> {
        let id = self
            .0
            .program_by_sync_id(program)
            .map_err(|e| e.to_string())?;
        self.0.env(&id).map_err(|err| err.to_string())
    }

    fn wasm(&self, program: &ProgramId) -> Result<Vec<u8>, String> {
        let id = self
            .0
            .program_by_sync_id(program)
            .map_err(|e| e.to_string())?;
        let program = programs::load_program(&self.0.data_dir, &id).map_err(|e| e.to_string())?;
        std::fs::read(&program.wasm_path).map_err(|e| e.to_string())
    }

    /// Finds the program the token is the key of, and lets the peer sync it by `program`.
    fn authorize(
        &self,
        program: &ProgramId,
        _: &PublicKey,
        token: Option<&str>,
    ) -> Result<(), String> {
        let token = token.ok_or("a valid api key is required as the token")?;
        let programs = programs::list_programs(&self.0.data_dir).map_err(|e| e.to_string())?;
        for candidate in programs {
            let expected = programs::load_api_key_for_program(&self.0.data_dir, &candidate.id)
                .map_err(|err| err.to_string())?;
            if !crate::api::constant_time_eq(token.as_bytes(), expected.as_bytes()) {
                continue;
            }
            if self.0.sync_id(&candidate.id).as_ref() != Some(program) {
                self.0
                    .aliases
                    .lock()
                    .unwrap()
                    .insert(*program, candidate.id);
            }
            return Ok(());
        }
        Err("a valid api key is required as the token".into())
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
