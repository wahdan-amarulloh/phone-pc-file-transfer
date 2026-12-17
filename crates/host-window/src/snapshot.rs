//! The window's snapshot of the Host's control face, and the observation loop
//! that fills it (issues #84, #102): one poll, one snapshot, one notification
//! path. The screens render from this snapshot; this module owns the reading.

use gpui_kit::Context;
use host_core::{
    default_adapter, ConnectedDevice, NetworkAdapter, PairingToken, PendingPairingRequest,
    DEFAULT_CONCURRENCY, DEFAULT_PORT,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::SharedHost;

/// How often the shell polls the Host's control face to fill the observed
/// state (issue #84): short enough that a flip is visible within one human
/// glance, and cheap because each poll reads only in-memory control-face
/// getters under the existing lock. The adapter enumeration is deliberately
/// not part of this tick: it is a blocking OS call, so it runs on its own
/// slow cadence ([`ADAPTER_OBSERVATION_ROUNDS`]).
pub(crate) const OBSERVATION_INTERVAL: Duration = Duration::from_millis(200);

/// How many [`OBSERVATION_INTERVAL`] rounds pass between adapter
/// enumerations, ten rounds, i.e. two seconds (issue #102): interfaces
/// appear or vanish at most a few times per session, while the enumeration
/// (`if_addrs::get_if_addrs`) is a blocking OS call that must not run five
/// times a second under the Host's lock. The window also refreshes the
/// adapter values at once when an event can change them — a successful
/// Start, a Stop, a new selection and the adapter menu opening — so the user
/// never sees a stale list after acting.
pub(crate) const ADAPTER_OBSERVATION_ROUNDS: u32 = 10;

/// Pairing requests, the connected Devices, and the control-face values the
/// cards mirror. One poll on the background runtime fills one snapshot and
/// notifies the entity only when it changes, so the values this snapshot
/// carries are never copied into the shell as lasting mirrors — every card and
/// the Devices screen (#49) read them from here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObservedState {
    /// Whether the Host requires Approval for a new Device while no password is
    /// set, as the control face reports it. A fresh Host run starts with
    /// Approval on; the value is in-memory only and survives Stop.
    pub(crate) approval_required: bool,
    /// The pending Pairing requests, in the order the control face reports
    /// them (issue #78). Empty while the Host is stopped: `Host::stop` clears
    /// the run's Pairing requests (issue #58).
    pub(crate) pending_pairing_requests: Vec<PendingPairingRequest>,
    /// The Devices with a live Session, in the control face's stable order
    /// (issue #79), as the Devices screen lists them (#49). Empty while the
    /// Host is stopped, because Stop ends every Session.
    pub(crate) connected_devices: Vec<ConnectedDevice>,
    /// The Shared Folders as the control face reports them (issue #81), the
    /// list the Settings card renders rows from. Settings outlive the run, so
    /// the list keeps showing while the Host is stopped.
    pub(crate) shared_folders: Vec<PathBuf>,
    /// The Receive Folder as the control face reports it (issue #82): the
    /// explicitly chosen folder, or the control face's default
    /// `<first Shared Folder>\Received` while no choice is stored. `None` only
    /// when there is also no Shared Folder, and that renders the card's unset
    /// state.
    pub(crate) receive_folder: Option<PathBuf>,
    /// The concurrency limit as the control face reports it (issue #82).
    pub(crate) concurrency: u32,
    /// Whether the Host starts the server on launch, as the control face
    /// reports it (issue #83). Off by default; the choice outlives the run.
    pub(crate) start_on_launch: bool,
    /// Whether a password is currently set, from the control face's
    /// `password_required` (issue #60).
    pub(crate) password_set: bool,
    /// The current Pairing Token (issue #61), `None` while no password is
    /// set, after the token is spent or expired, or after a Stop cleared the
    /// run. The window never expires it itself: a spent or expired token
    /// simply stops admitting host-side until Regenerate mints a fresh one.
    pub(crate) pairing_token: Option<PairingToken>,
    /// The Connection card's adapter list as the control face reports it
    /// (issue #45), empty before the first poll.
    pub(crate) adapters: Vec<NetworkAdapter>,
    /// The adapter the picker shows (issue #45): the control face's stored
    /// selection re-resolved against `adapters` by its IPv4 identity, falling
    /// back to the private-LAN default while no stored selection matches.
    /// `None` when `adapters` is empty.
    pub(crate) selected_adapter: Option<NetworkAdapter>,
    /// The preferred port applied on the next Start (issue #45), as the
    /// control face reports it: the stored port, or [`DEFAULT_PORT`] while
    /// none is stored.
    pub(crate) preferred_port: u16,
    /// The selected adapter's URL on the running Host (`url_for`, #41), `None`
    /// while the Host is stopped or no adapter is selected. It is composed by
    /// the poll from the control face (issue #102): it is never a separate
    /// `Shell` field, and the poll is the only thing that ever writes it.
    pub(crate) connection_url: Option<String>,
}

impl Default for ObservedState {
    /// The snapshot before the first poll: everything unset, with the
    /// concurrency at the limit a fresh Host reports, so the field's first
    /// frame shows the same default the control face will.
    fn default() -> Self {
        Self {
            approval_required: false,
            pending_pairing_requests: Vec::new(),
            connected_devices: Vec::new(),
            shared_folders: Vec::new(),
            receive_folder: None,
            concurrency: DEFAULT_CONCURRENCY,
            start_on_launch: false,
            password_set: false,
            pairing_token: None,
            adapters: Vec::new(),
            selected_adapter: None,
            preferred_port: DEFAULT_PORT,
            connection_url: None,
        }
    }
}

impl ObservedState {
    /// Overwrites the cheap control-face getters' values with one round's
    /// reads (issues #84, #102): the getters are in-memory reads under the
    /// existing lock, so every observation round carries them. The adapter
    /// values are left as they are; [`observe_adapters`] owns them.
    fn merge_control_face(&mut self, cheap: ControlFaceObservation) {
        self.approval_required = cheap.approval_required;
        self.pending_pairing_requests = cheap.pending_pairing_requests;
        self.connected_devices = cheap.connected_devices;
        self.shared_folders = cheap.shared_folders;
        self.receive_folder = cheap.receive_folder;
        self.concurrency = cheap.concurrency;
        self.start_on_launch = cheap.start_on_launch;
        self.password_set = cheap.password_set;
        self.pairing_token = cheap.pairing_token;
        self.preferred_port = cheap.preferred_port;
    }
}

/// One round's reads of the control face's cheap, in-memory getters
/// (issues #84, #102): the values [`OBSERVATION_INTERVAL`] can carry on every
/// round because none of them touches the OS.
struct ControlFaceObservation {
    approval_required: bool,
    pending_pairing_requests: Vec<PendingPairingRequest>,
    connected_devices: Vec<ConnectedDevice>,
    shared_folders: Vec<PathBuf>,
    receive_folder: Option<PathBuf>,
    concurrency: u32,
    start_on_launch: bool,
    password_set: bool,
    pairing_token: Option<PairingToken>,
    preferred_port: u16,
}

/// One adapter enumeration's result (issue #102): the Connection card's
/// adapter values, read in one pass under the Host's lock. The free function
/// [`observe_adapters`] produces it on the slow adapter cadence, and reads
/// `None` past a failed enumeration so the poll keeps the previously observed
/// values instead of blanking them.
struct AdapterObservation {
    adapters: Vec<NetworkAdapter>,
    selected_adapter: Option<NetworkAdapter>,
    connection_url: Option<String>,
}

/// Reads the control face's cheap getters under the existing lock
/// (issues #84, #102). Blocking work must never land here: this runs on
/// every [`OBSERVATION_INTERVAL`] round while the Host's tasks may be waiting
/// for the lock.
async fn observe_control_face(host: &SharedHost) -> ControlFaceObservation {
    let host = host.lock().await;
    ControlFaceObservation {
        approval_required: host.approval_required(),
        pending_pairing_requests: host.pending_pairing_requests(),
        connected_devices: host.connected_devices(),
        shared_folders: host.shared_folders(),
        receive_folder: host.receive_folder(),
        concurrency: host.concurrency(),
        start_on_launch: host.start_on_launch(),
        password_set: host.password_required(),
        pairing_token: host.pairing_token(),
        preferred_port: host
            .preferred_port()
            .filter(|port| *port > 0)
            .unwrap_or(DEFAULT_PORT),
    }
}

/// Enumerates the adapters and composes the Connection card's values under
/// the Host's lock (issues #45, #102). Runs on the slow adapter cadence, not
/// on every observation round, because `list_adapters` is a blocking OS
/// call. `None` when the enumeration fails: the caller keeps the previously
/// observed adapter values rather than replacing them with empty ones, so one
/// transient failure never blanks the card or drops the QR.
async fn observe_adapters(host: &SharedHost) -> Option<AdapterObservation> {
    let host = host.lock().await;
    // The stored selection re-resolves by IPv4 identity so a re-ordered
    // adapter list keeps the selection (issue #45); with none stored the
    // private-LAN default applies.
    let adapters = host.list_adapters().ok()?;
    let selected_adapter = host
        .selected_adapter()
        .and_then(|ipv4| {
            adapters
                .iter()
                .find(|adapter| adapter.ipv4 == ipv4)
                .cloned()
        })
        .or_else(|| default_adapter(&adapters).map(|selection| selection.adapter));
    let connection_url = selected_adapter
        .as_ref()
        .and_then(|adapter| host.url_for(adapter));
    Some(AdapterObservation {
        adapters,
        selected_adapter,
        connection_url,
    })
}

/// The observation loop: one poll, one snapshot, one notification path
/// (issue #84). Owns the loop's own state — the Host to read, the adapter
/// refresh flag it shares with the events that can change the adapter values,
/// and the last observed snapshot it diffs each round against.
pub(crate) struct Observation {
    host: SharedHost,
    adapter_refresh_requested: Arc<AtomicBool>,
    last: ObservedState,
}

impl Observation {
    /// Creates the loop for `Shell::with_folder_picker` to start; the shell
    /// keeps its own clone of the refresh flag so its events can request an
    /// adapter refresh.
    pub(crate) fn new(host: SharedHost, adapter_refresh_requested: Arc<AtomicBool>) -> Self {
        Self {
            host,
            adapter_refresh_requested,
            last: ObservedState::default(),
        }
    }

    /// Runs the loop on the background runtime. The first round reads at
    /// once, so the window's first frame renders what the control face
    /// already reports instead of `ObservedState`'s defaults; later rounds
    /// wait `OBSERVATION_INTERVAL` between rounds. The adapters ride the
    /// slower [`ADAPTER_OBSERVATION_ROUNDS`] cadence and refresh at once when
    /// the refresh flag is set (issue #102). On every round the loop reads
    /// the control face under the existing lock, merges the reads into the
    /// last observed snapshot, and applies `apply` only when the snapshot
    /// differs, so every mirrored value follows what the Host reports rather
    /// than an optimistic guess (issues #84, #102).
    ///
    /// `apply` receives each new snapshot and must store it unchanged: the
    /// loop never re-reads the shell, so anything that wrote `Shell::observed`
    /// optimistically could make a later round compare equal to the last
    /// snapshot, skip the apply, and leave the shell stale.
    pub(crate) fn spawn<T: 'static>(
        mut self,
        cx: &mut Context<T>,
        apply: impl Fn(&mut T, &mut Context<T>, ObservedState) + 'static,
    ) {
        let observing_host = Arc::clone(&self.host);
        let cadence = Arc::clone(&self.adapter_refresh_requested);
        cx.spawn(async move |this, cx| {
            // Starting at 0 makes round 0 enumerate the adapters, so the
            // first frame has a list instead of waiting
            // `ADAPTER_OBSERVATION_ROUNDS` rounds.
            let mut next_adapter_round = 0u32;
            let mut round = 0u32;
            loop {
                let refresh_adapters =
                    cadence.swap(false, Ordering::Relaxed) || round >= next_adapter_round;
                if refresh_adapters {
                    next_adapter_round = round + ADAPTER_OBSERVATION_ROUNDS;
                }
                let cheap = observe_control_face(&observing_host).await;
                // `None` while this round does not refresh the adapters, and
                // also when a refresh's enumeration fails: either way the poll
                // keeps the previously observed adapter values, so one failed
                // enumeration never blanks the Connection card (issue #102).
                let adapters = if refresh_adapters {
                    observe_adapters(&observing_host).await
                } else {
                    None
                };
                let last = &mut self.last;
                let alive = this
                    .update(cx, |this, cx| {
                        let mut observed = last.clone();
                        observed.merge_control_face(cheap);
                        if let Some(AdapterObservation {
                            adapters,
                            selected_adapter,
                            connection_url,
                        }) = adapters
                        {
                            observed.adapters = adapters;
                            observed.selected_adapter = selected_adapter;
                            observed.connection_url = connection_url;
                        }
                        if *last != observed {
                            apply(this, cx, observed.clone());
                            *last = observed;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                round += 1;
                // The wait sits between rounds, after the two `host.lock()`
                // guards have been dropped, so it never holds the lock and
                // the Host's tasks can make progress.
                cx.background_executor().timer(OBSERVATION_INTERVAL).await;
            }
        })
        .detach();
    }
}
