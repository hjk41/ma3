//! Bounded in-memory MCP session registry (`Mcp-Session-Id`).

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

const MAX_SESSIONS: usize = 10_000;

#[derive(Default)]
struct Store {
    clients: HashMap<String, String>,
    order: VecDeque<String>,
}

static SESSIONS: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

/// Remember the `clientInfo.name@version` reported during `initialize`.
pub fn remember(session_id: &str, client: Option<String>) {
    let Some(client) = client else {
        return;
    };
    let Ok(mut store) = SESSIONS.lock() else {
        return;
    };
    if store
        .clients
        .insert(session_id.to_owned(), client)
        .is_none()
    {
        store.order.push_back(session_id.to_owned());
    }
    while store.clients.len() > MAX_SESSIONS {
        let Some(oldest) = store.order.pop_front() else {
            break;
        };
        store.clients.remove(&oldest);
    }
}

/// Look up the client remembered for a session id (also refreshes its LRU slot).
pub fn client_for(session_id: &str) -> Option<String> {
    let mut store = SESSIONS.lock().ok()?;
    let client = store.clients.get(session_id)?.clone();
    if let Some(position) = store.order.iter().position(|id| id == session_id)
        && let Some(id) = store.order.remove(position)
    {
        store.order.push_back(id);
    }
    Some(client)
}
