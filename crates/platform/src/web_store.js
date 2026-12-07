// The web build's storage in IndexedDB, database "quarter":
//
// "secrets" (encrypted at rest):
//   "wrap"      a non-extractable AES-GCM 256 CryptoKey (IndexedDB stores
//               CryptoKey objects as they are, still non-extractable)
//   <account>   { iv: Uint8Array(12), ct: ArrayBuffer }
// "db":
//   "main"      the demo's SQLite database (a snapshot of the in-memory one)
//
// Encryption keeps keys out of plain sight (devtools, disk). Script running
// on this origin can still decrypt them; nothing in a browser prevents that.

const DB = "quarter";
const VERSION = 2;
const STORE = "secrets";
const DB_STORE = "db";
const WRAP = "wrap";

function done(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function open() {
  const request = indexedDB.open(DB, VERSION);
  request.onupgradeneeded = () => {
    for (const name of [STORE, DB_STORE]) {
      if (!request.result.objectStoreNames.contains(name)) request.result.createObjectStore(name);
    }
  };
  return done(request);
}

function store(db, mode, name = STORE) {
  return db.transaction(name, mode).objectStore(name);
}

async function wrapKey(db) {
  let key = await done(store(db, "readonly").get(WRAP));
  if (!key) {
    key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, [
      "encrypt",
      "decrypt",
    ]);
    await done(store(db, "readwrite").put(key, WRAP));
  }
  return key;
}

// Writes run one at a time, in order, so a quick set-then-delete can't land
// out of order.
let queue = Promise.resolve();
function serial(task) {
  const run = queue.then(task);
  queue = run.catch(() => {});
  return run;
}

async function withDb(task, { crypto = true } = {}) {
  const db = await open();
  try {
    return await task(db, crypto ? await wrapKey(db) : null);
  } finally {
    db.close();
  }
}

// Every saved secret as [[account, secret], …]. Ones that can't be
// decrypted (a lost wrapping key) are skipped.
export function loadSecrets() {
  return serial(() =>
    withDb(async (db, key) => {
      const s = store(db, "readonly");
      const [names, values] = await Promise.all([done(s.getAllKeys()), done(s.getAll())]);
      const out = [];
      for (let i = 0; i < names.length; i++) {
        if (names[i] === WRAP) continue;
        try {
          const plain = await crypto.subtle.decrypt(
            { name: "AES-GCM", iv: values[i].iv },
            key,
            values[i].ct,
          );
          out.push([String(names[i]), new TextDecoder().decode(plain)]);
        } catch (e) {
          console.warn(`quarter: could not decrypt saved secret ${names[i]}`, e);
        }
      }
      return out;
    }),
  );
}

export function putSecret(account, secret) {
  return serial(() =>
    withDb(async (db, key) => {
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const ct = await crypto.subtle.encrypt(
        { name: "AES-GCM", iv },
        key,
        new TextEncoder().encode(secret),
      );
      await done(store(db, "readwrite").put({ iv, ct }, account));
    }),
  );
}

export function deleteSecret(account) {
  return serial(() =>
    withDb(async (db) => {
      await done(store(db, "readwrite").delete(account));
    }),
  );
}

// The saved database snapshot (a Uint8Array), or undefined.
export function loadDb() {
  return serial(() =>
    withDb((db) => done(store(db, "readonly", DB_STORE).get("main")), { crypto: false }),
  );
}

export function saveDb(view) {
  // `view` looks into wasm memory, which is reused once this returns: copy
  // it now, before the queued write runs.
  const bytes = new Uint8Array(view);
  return serial(() =>
    withDb((db) => done(store(db, "readwrite", DB_STORE).put(bytes, "main")), { crypto: false }),
  );
}

// Reset Demo: forgets the database, every secret and the wrapping key.
export function resetAll() {
  return serial(() =>
    withDb(
      (db) => {
        const tx = db.transaction([STORE, DB_STORE], "readwrite");
        tx.objectStore(STORE).clear();
        tx.objectStore(DB_STORE).clear();
        return new Promise((resolve, reject) => {
          tx.oncomplete = () => resolve();
          tx.onerror = () => reject(tx.error);
        });
      },
      { crypto: false },
    ),
  );
}
