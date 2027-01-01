/**
 * Remember the last overlay across page reloads.
 *
 * The overlay's full state (image, position, scale, animation) is exactly
 * what `exportToWallDevJson()` already serialises, so persistence reuses that
 * envelope and restores it through `applyWallDevExport()` — the same path an
 * import/autoload takes, which keeps every component (image layer, dots,
 * coord inputs, scale controls, animation) in sync for free.
 *
 * Storage is IndexedDB, not localStorage: a template's `image_data_url` is a
 * data URL that routinely runs into several MB, well past the ~5 MB
 * localStorage ceiling.
 *
 * Changes are tracked through the `wd:overlay-changed` event that the
 * overlay mutators emit; an empty overlay deletes the saved record so a
 * cleared canvas stays cleared after reload.
 */
import { exportToWallDevJson, applyWallDevExport } from "./walldev-config";
import { overlayData } from "./overlay";
import { errMsg } from "./helpers";
import { log } from "./log";

const DB_NAME = "walldev";
const STORE = "kv";
const KEY = "lastOverlay";
const SAVE_DEBOUNCE_MS = 800;

let dbPromise: Promise<IDBDatabase> | null = null;
function db(): Promise<IDBDatabase> {
  if (dbPromise) return dbPromise;
  dbPromise = new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, 1);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(STORE)) req.result.createObjectStore(STORE);
    };
    req.onsuccess = () => {
      const connection = req.result;
      connection.onversionchange = () => {
        connection.close();
        dbPromise = null;
      };
      connection.onclose = () => { dbPromise = null; };
      resolve(connection);
    };
    req.onerror = () => { dbPromise = null; reject(req.error); };
  });
  return dbPromise;
}

function tx<T>(mode: IDBTransactionMode, run: (s: IDBObjectStore) => IDBRequest): Promise<T> {
  return db().then(
    (d) =>
      new Promise<T>((resolve, reject) => {
        const transaction = d.transaction(STORE, mode);
        const r = run(transaction.objectStore(STORE));
        // A successful request can still be rolled back at commit.
        transaction.oncomplete = () => resolve(r.result as T);
        transaction.onabort = () => reject(transaction.error ?? new Error("overlay transaction aborted"));
      }),
  );
}

const idbGet = <T>(key: string) => tx<T>("readonly", (s) => s.get(key));
const idbSet = (key: string, val: unknown) => tx<unknown>("readwrite", (s) => s.put(val, key));
const idbDel = (key: string) => tx<unknown>("readwrite", (s) => s.delete(key));

let saveTimer: number | null = null;
let lastSource = "";

function flushPending(): void {
  if (saveTimer !== null) void flushOverlaySave();
}

function scheduleSave(): void {
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = window.setTimeout(flushPending, SAVE_DEBOUNCE_MS);
  // Coalesce the synchronous image, position and animation setters. Only
  // debounce subsequent edits such as dragging the same template.
  const source = overlayData.srcOrig || overlayData.src;
  if (source !== lastSource) {
    lastSource = source;
    queueMicrotask(flushPending);
  }
}

/** Start listening for overlay changes and persisting them. */
export function wireOverlayPersistence(): void {
  document.addEventListener("wd:overlay-changed", scheduleSave);
  window.addEventListener("pagehide", flushPending);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) flushPending();
  });
  log.ok("OVERLAY_PERSIST", "wired");
}

/** Persist immediately (skip the debounce). Used before a teleport reload so
 *  the caller waits for the transaction to finish before navigating. */
export async function flushOverlaySave(): Promise<void> {
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  try {
    if (!overlayData.src) await idbDel(KEY);
    else await idbSet(KEY, exportToWallDevJson({}));
  } catch (e) {
    log.warn("OVERLAY_PERSIST", `flush failed: ${errMsg(e)}`);
  }
}

/** Re-apply the last saved overlay, if any. Returns true when one was loaded. */
export async function restoreLastOverlay(): Promise<boolean> {
  try {
    const saved = await idbGet<any>(KEY);
    if (overlayData.src || !saved?.template?.image_data_url) return false;
    await applyWallDevExport(saved);
    log.ok("OVERLAY_PERSIST", `restored overlay @ (${saved.template.x},${saved.template.y})`);
    return true;
  } catch (e) {
    log.warn("OVERLAY_PERSIST", `restore failed: ${errMsg(e)}`);
    return false;
  }
}

/** Forget the saved overlay (used by the Clear button). */
export async function clearPersistedOverlay(): Promise<void> {
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = null;
  try {
    await idbDel(KEY);
  } catch (e) {
    log.warn("OVERLAY_PERSIST", `clear failed: ${errMsg(e)}`);
  }
}
