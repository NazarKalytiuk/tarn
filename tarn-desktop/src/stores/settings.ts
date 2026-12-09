import { Store } from "@tauri-apps/plugin-store";
import { createSignal } from "solid-js";
import { asAppError, getTarnBinary, setTarnBinary } from "../ipc";
import type { BinaryInfo } from "../ipc/types";

const STORE_FILE = "studio.json";
const KEY = "tarn_binary";

/** The `tarn` Studio runs, once known. */
const [tarnBinary, setTarnBinaryInfo] = createSignal<BinaryInfo | null>(null);
/** Why the binary chosen in Settings could not be used, if it could not. */
const [binaryError, setBinaryError] = createSignal<string | null>(null);
export { tarnBinary, binaryError };

let storePromise: Promise<Store> | null = null;

function store(): Promise<Store> {
  storePromise ??= Store.load(STORE_FILE);
  return storePromise;
}

/**
 * Apply the binary chosen in Settings in an earlier session. When it no
 * longer answers, Studio runs the `tarn` it finds and Settings says why.
 */
export async function loadSettings(): Promise<void> {
  const saved = await (await store()).get<string>(KEY);
  if (typeof saved === "string" && saved !== "") {
    try {
      setTarnBinaryInfo(await setTarnBinary(saved));
      setBinaryError(null);
      return;
    } catch (err) {
      setBinaryError(`${saved}: ${asAppError(err).message}`);
    }
  }
  await refreshBinaryInfo();
}

/** Look up the binary Studio runs now; `null` when it has none. */
export async function refreshBinaryInfo(): Promise<void> {
  try {
    setTarnBinaryInfo(await getTarnBinary());
  } catch {
    setTarnBinaryInfo(null);
  }
}

/**
 * Run `path` as `tarn` from now on and remember it, or with `null` go
 * back to the binary Studio finds. Rejects with the reason a path is
 * not a working `tarn`.
 */
export async function chooseTarnBinary(path: string | null): Promise<void> {
  const info = await setTarnBinary(path);
  const s = await store();
  if (path === null) {
    await s.delete(KEY);
  } else {
    await s.set(KEY, path);
  }
  await s.save();
  setTarnBinaryInfo(info);
  setBinaryError(null);
}
