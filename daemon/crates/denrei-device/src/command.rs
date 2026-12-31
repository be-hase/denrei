//! The device driven by JSON commands: what the app calls, and the end-to-end test
//! on stdin. The answer is JSON too, `null` for most.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::pair::{PairName, check_link};
use crate::{Device, PairedHost, Service};

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Command {
    Connect {
        host: String,
    },
    Disconnect {
        host: String,
        keep: bool,
    },
    /// `json`: the message, as text.
    Send {
        host: String,
        id: String,
        json: String,
    },
    Cancel {
        host: String,
        id: String,
    },
    Network {
        interfaces: Option<Vec<String>>,
        no_local: bool,
        moved: Option<bool>,
    },
    Services {
        services: Vec<Service>,
        #[serde(default)]
        denied: bool,
    },
    ServicesStopped,
    /// The number of the latest link: events say theirs.
    LastLink,
    Hosts,
    /// Answers with the record as stored, or `null`.
    Add {
        record: PairedHost,
    },
    /// Answers whether it was stored. An empty name brings the Mac's own back.
    Rename {
        host: String,
        name: String,
    },
    /// Answers whether it was stored.
    HubLink {
        host: String,
        on: bool,
    },
    /// Answers whether it was stored. What isn't given stays as it is.
    Notify {
        host: String,
        on: Option<Vec<String>>,
        told: Option<Vec<String>>,
    },
    /// What the system lets the app do with notifications.
    Notifies {
        shows: Option<bool>,
        token: Option<String>,
    },
    /// Answers with what a notification says, or `null`.
    ReadNotification {
        host: String,
        message: String,
    },
    /// The hubs that pass on a Mac's notifications: ids. Empty for one that sends its own.
    NotifyHubs {
        host: String,
    },
    /// The hub each Mac that has one is reached through, or would be if the user hadn't turned
    /// that off: ids by id.
    Hubs,
    Remove {
        host: String,
        tell: bool,
    },
    Unpair {
        record: PairedHost,
    },
    StopUnpairing {
        host: String,
    },
    Foreground {
        on: bool,
    },
    /// Answers with `{"host": id}`, or `{"error": …}`.
    CheckLink {
        link: String,
    },
    /// Answers with the pairing's number.
    Pair {
        link: String,
        name: String,
        model: String,
    },
    AnswerPairing {
        pairing: u64,
        matches: bool,
    },
}

impl Device {
    /// Runs one command. An error is one of the caller's: a command that can't be read.
    pub fn call(&self, command: &[u8]) -> Result<Value, serde_json::Error> {
        match serde_json::from_slice(command)? {
            Command::Connect { host } => self.connect(&host),
            Command::Disconnect { host, keep } => self.disconnect(&host, keep),
            Command::Send { host, id, json } => self.send(&host, id, json.into_bytes()),
            Command::Cancel { host, id } => self.cancel(&host, id),
            Command::Network {
                interfaces,
                no_local,
                moved,
            } => self.network(interfaces, no_local, moved),
            Command::Services { services, denied } => self.services(services, denied),
            Command::ServicesStopped => self.services_stopped(),
            Command::LastLink => return Ok(self.last_link().into()),
            Command::Hosts => return serde_json::to_value(self.hosts()),
            Command::Add { record } => return serde_json::to_value(self.add(record)),
            Command::Rename { host, name } => return Ok(self.rename(&host, &name).into()),
            Command::HubLink { host, on } => return Ok(self.set_hub_link(&host, on).into()),
            Command::Notify { host, on, told } => {
                return Ok(self.set_notify(&host, on, told).into());
            }
            Command::Notifies { shows, token } => self.notifies(shows, token),
            Command::ReadNotification { host, message } => {
                return Ok(self.read_notification(&host, &message));
            }
            Command::NotifyHubs { host } => return Ok(self.notify_hubs(&host).into()),
            Command::Hubs => {
                let hosts = self.hosts();
                let hubs = hosts.iter().filter_map(|h| {
                    let on = PairedHost {
                        hub_link_off: false,
                        ..h.clone()
                    };
                    let hub = on.find_hub(&hosts)?;
                    Some((h.id.clone(), Value::from(hub.id.as_str())))
                });
                return Ok(Value::Object(hubs.collect()));
            }
            Command::Remove { host, tell } => self.remove(&host, tell),
            Command::Unpair { record } => self.unpair(record),
            Command::StopUnpairing { host } => self.stop_unpairing(&host),
            Command::Foreground { on } => self.foreground(on),
            Command::CheckLink { link } => {
                return Ok(match check_link(&link) {
                    Ok(host) => json!({"host": host}),
                    Err(e) => json!({"error": e}),
                });
            }
            Command::Pair { link, name, model } => {
                return Ok(self.pair(&link, PairName { name, model }).into());
            }
            Command::AnswerPairing { pairing, matches } => self.answer_pairing(pairing, matches),
        }
        Ok(Value::Null)
    }
}
