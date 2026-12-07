//! Secrets in the macOS login Keychain, kept together in **one** item.
//!
//! Each Keychain item has its own access list, so macOS asks for the login
//! password once per item whenever it does not recognise the app (a new
//! ad-hoc build, a first launch). Keeping every secret as a JSON map in a
//! single item means at most one prompt. The map is read once and cached in
//! memory, so later reads do not touch the Keychain.
//!
//! Older builds stored one item per account. [`Store::get`] moves such an item
//! into the shared one the first time its account is asked for, then deletes
//! it.

use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

/// Keychain service of every item Quarter writes.
const SERVICE: &str = "Quarter";
/// Account of the shared item holding all secrets.
const BUNDLE_ACCOUNT: &str = "secrets";
/// `errSecItemNotFound`.
const NOT_FOUND: i32 = -25300;

/// Raw access to items of [`SERVICE`]. `Ok(None)` = no such item; `Err`
/// = the Keychain could not be read (locked, prompt cancelled, …).
trait Backend {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, String>;
    fn write(&self, account: &str, data: &[u8]) -> Result<(), String>;
    fn remove(&self, account: &str);
}

struct Keychain;

impl Backend for Keychain {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, String> {
        match security_framework::passwords::get_generic_password(SERVICE, account) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(&self, account: &str, data: &[u8]) -> Result<(), String> {
        security_framework::passwords::set_generic_password(SERVICE, account, data)
            .map_err(|e| e.to_string())
    }

    fn remove(&self, account: &str) {
        let _ = security_framework::passwords::delete_generic_password(SERVICE, account);
    }
}

/// The cached contents of the shared item.
#[derive(Default)]
struct Loaded {
    secrets: BTreeMap<String, String>,
    /// Accounts already looked up as old per-account items.
    legacy_checked: HashSet<String>,
}

struct Store<B> {
    backend: B,
    /// `None` until the shared item has been read successfully. A failed
    /// read is retried next time and never replaced by an empty map, so a
    /// cancelled prompt cannot wipe the saved secrets.
    loaded: Mutex<Option<Loaded>>,
}

impl<B: Backend> Store<B> {
    const fn new(backend: B) -> Self {
        Self { backend, loaded: Mutex::new(None) }
    }

    fn with_loaded<R>(&self, f: impl FnOnce(&B, &mut Loaded) -> R) -> Result<R, String> {
        let mut guard = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let secrets = match self.backend.read(BUNDLE_ACCOUNT)? {
                Some(bytes) => serde_json::from_slice(&bytes)
                    .map_err(|e| format!("the saved secrets are unreadable: {e}"))?,
                None => BTreeMap::new(),
            };
            *guard = Some(Loaded { secrets, legacy_checked: HashSet::new() });
        }
        Ok(f(&self.backend, guard.as_mut().expect("loaded above")))
    }

    fn save(backend: &B, loaded: &Loaded) -> Result<(), String> {
        let json = serde_json::to_vec(&loaded.secrets).map_err(|e| e.to_string())?;
        backend.write(BUNDLE_ACCOUNT, &json)
    }

    fn get(&self, account: &str) -> Option<String> {
        self.with_loaded(|backend, loaded| {
            if let Some(secret) = loaded.secrets.get(account) {
                return Some(secret.clone());
            }
            if loaded.legacy_checked.contains(account) {
                return None;
            }
            // An error (e.g. a cancelled prompt) is not remembered, so the
            // old item is tried again next time.
            let old = backend.read(account).ok()?;
            loaded.legacy_checked.insert(account.to_string());
            let secret = String::from_utf8(old?).ok().filter(|s| !s.is_empty())?;
            loaded.secrets.insert(account.to_string(), secret.clone());
            if Self::save(backend, loaded).is_ok() {
                backend.remove(account);
            }
            Some(secret)
        })
        .ok()
        .flatten()
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.with_loaded(|backend, loaded| {
            let previous = loaded.secrets.insert(account.to_string(), secret.to_string());
            if let Err(e) = Self::save(backend, loaded) {
                match previous {
                    Some(p) => loaded.secrets.insert(account.to_string(), p),
                    None => loaded.secrets.remove(account),
                };
                return Err(e);
            }
            loaded.legacy_checked.insert(account.to_string());
            backend.remove(account);
            Ok(())
        })
        .and_then(|r| r)
        .map_err(|e| format!("could not save to the Keychain: {e}"))
    }

    fn delete(&self, account: &str) {
        let _ = self.with_loaded(|backend, loaded| {
            if loaded.secrets.remove(account).is_some() {
                let _ = Self::save(backend, loaded);
            }
            loaded.legacy_checked.insert(account.to_string());
            backend.remove(account);
        });
    }
}

static STORE: Store<Keychain> = Store::new(Keychain);

pub fn get(account: &str) -> Option<String> {
    STORE.get(account)
}

pub fn set(account: &str, secret: &str) -> Result<(), String> {
    STORE.set(account, secret)
}

pub fn delete(account: &str) {
    STORE.delete(account)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        items: RefCell<HashMap<String, Vec<u8>>>,
        reads: Cell<usize>,
        locked: Cell<bool>,
    }

    impl Backend for &Fake {
        fn read(&self, account: &str) -> Result<Option<Vec<u8>>, String> {
            self.reads.set(self.reads.get() + 1);
            if self.locked.get() {
                return Err("user canceled".into());
            }
            Ok(self.items.borrow().get(account).cloned())
        }
        fn write(&self, account: &str, data: &[u8]) -> Result<(), String> {
            if self.locked.get() {
                return Err("user canceled".into());
            }
            self.items.borrow_mut().insert(account.into(), data.to_vec());
            Ok(())
        }
        fn remove(&self, account: &str) {
            self.items.borrow_mut().remove(account);
        }
    }

    fn accounts(fake: &Fake) -> Vec<String> {
        let mut v: Vec<_> = fake.items.borrow().keys().cloned().collect();
        v.sort();
        v
    }

    #[test]
    fn all_secrets_share_one_item() {
        let fake = Fake::default();
        let store = Store::new(&fake);
        store.set("openai:api-key", "sk-1").unwrap();
        store.set("chatgpt:plan", "{\"a\":1}").unwrap();
        assert_eq!(accounts(&fake), [BUNDLE_ACCOUNT]);

        let reopened = Store::new(&fake);
        assert_eq!(reopened.get("openai:api-key").as_deref(), Some("sk-1"));
        assert_eq!(reopened.get("chatgpt:plan").as_deref(), Some("{\"a\":1}"));
        reopened.delete("openai:api-key");
        assert_eq!(Store::new(&fake).get("openai:api-key"), None);
    }

    #[test]
    fn reads_are_cached_after_the_first() {
        let fake = Fake::default();
        let store = Store::new(&fake);
        store.set("k", "v").unwrap();
        let before = fake.reads.get();
        for _ in 0..5 {
            assert_eq!(store.get("k").as_deref(), Some("v"));
        }
        assert_eq!(fake.reads.get(), before);
    }

    #[test]
    fn old_per_account_items_move_into_the_shared_one() {
        let fake = Fake::default();
        fake.items.borrow_mut().insert("teamwork:https://x".into(), b"key".to_vec());
        let store = Store::new(&fake);
        assert_eq!(store.get("teamwork:https://x").as_deref(), Some("key"));
        assert_eq!(accounts(&fake), [BUNDLE_ACCOUNT]);
        assert_eq!(Store::new(&fake).get("teamwork:https://x").as_deref(), Some("key"));

        // A missing account is looked up as an old item only once.
        let before = fake.reads.get();
        assert_eq!(store.get("missing"), None);
        assert_eq!(store.get("missing"), None);
        assert_eq!(fake.reads.get(), before + 1);
    }

    #[test]
    fn a_failed_read_never_overwrites_saved_secrets() {
        let fake = Fake::default();
        Store::new(&fake).set("k", "v").unwrap();

        let store = Store::new(&fake);
        fake.locked.set(true);
        assert_eq!(store.get("k"), None);
        assert!(store.set("other", "x").is_err());
        fake.locked.set(false);
        assert_eq!(store.get("k").as_deref(), Some("v"));
        store.set("other", "x").unwrap();
        assert_eq!(Store::new(&fake).get("k").as_deref(), Some("v"));
    }
}
