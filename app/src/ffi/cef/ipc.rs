//! The sealed message bridge, browser side (0.39.0; see `lb_core::ipcseal`).
//!
//! Renderers get the browser's public key on their command line ([`add_to_child`]) and send
//! every bridge message sealed to it; each names its renderer's public key, kept here by frame,
//! so a secret answer (a fill, a revealed password) is sealed back to the frame that will use it
//! ([`sealed_message`]). The engine's copies of these messages are ciphertext. The browser's
//! private key is sealed under the memory key and opened only to open a message.

use cef::*;
use lb_core::ipcseal;
use lb_core::memseal;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use zeroize::Zeroizing;

/// The renderer's switch with the browser's public key (hex).
pub(super) const KEY_SWITCH: &str = "krunk-ipc-key";
/// Browser → page, sealed (a binary argument).
pub(super) const SEALED_TO_PAGE: &str = "lb.sevt";
/// Reply keys kept at most (frames come and go; a full table starts over).
const MAX_REPLY_KEYS: usize = 4096;

struct BrowserKey {
    /// The private key, pinned under the memory key (`memseal::pin`).
    sk: usize,
    pk: [u8; 32],
}

static KEY: OnceLock<Option<BrowserKey>> = OnceLock::new();

fn browser_key() -> Option<&'static BrowserKey> {
    KEY.get_or_init(|| {
        let (sk, pk) = ipcseal::keypair()?;
        Some(BrowserKey { sk: memseal::pin(sk.as_ref()).ok()?, pk })
    })
    .as_ref()
}

thread_local! {
    /// The renderer key each frame named in its last sealed message, by frame id (UI thread).
    static REPLY: RefCell<HashMap<String, [u8; 32]>> = RefCell::new(HashMap::new());
}

/// Gives a renderer the browser's public key.
pub(super) fn add_to_child(cl: &mut CommandLine) {
    let kind = CefString::from(&cl.switch_value(Some(&CefString::from("type")))).to_string();
    if kind != "renderer" {
        return;
    }
    if let Some(k) = browser_key() {
        cl.append_switch_with_value(
            Some(&CefString::from(KEY_SWITCH)),
            Some(&CefString::from(ipcseal::key_hex(&k.pk).as_str())),
        );
    }
}

/// The text of a bridge message from frame `frame_id` (argument 0): opened when sealed (and the
/// frame's reply key noted), as it is when a renderer sent it plain. `None`: a seal that doesn't
/// open (dropped).
pub(super) fn open_incoming(args: &ListValue, frame_id: &str) -> Option<Zeroizing<String>> {
    if args.get_type(0) != ValueType::BINARY {
        return Some(Zeroizing::new(CefString::from(&args.string(0)).to_string()));
    }
    let bin = args.binary(0)?;
    let mut data = vec![0u8; bin.size()];
    if !data.is_empty() {
        bin.data(Some(&mut data), 0);
    }
    let k = browser_key()?;
    let opened = memseal::open_pinned(k.sk).ok().and_then(|sk| {
        let sk: &[u8; 32] = sk.as_slice().try_into().ok()?;
        ipcseal::open(sk, &data)
    });
    let Some((reply, mut pt)) = opened else {
        crate::log::warning!("a sealed page message did not open (dropped)");
        return None;
    };
    if let Some(r) = reply {
        REPLY.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() >= MAX_REPLY_KEYS && !m.contains_key(frame_id) {
                m.clear();
            }
            m.insert(frame_id.to_string(), r);
        });
    }
    // Moves the buffer (no copy).
    match String::from_utf8(std::mem::take(&mut *pt)) {
        Ok(s) => Some(Zeroizing::new(s)),
        Err(e) => {
            let _ = Zeroizing::new(e.into_bytes());
            None
        }
    }
}

/// `json` sealed to the renderer of frame `frame_id`, as a process message; `None` when that
/// frame has not named a key (the caller decides).
pub(super) fn sealed_message(frame_id: &str, json: &str) -> Option<ProcessMessage> {
    let to = REPLY.with(|m| m.borrow().get(frame_id).copied())?;
    let sealed = ipcseal::seal(&to, None, json.as_bytes())?;
    let mut bin = binary_value_create(Some(&sealed))?;
    let message = process_message_create(Some(&CefString::from(SEALED_TO_PAGE)))?;
    message.argument_list()?.set_binary(0, Some(&mut bin));
    Some(message)
}
