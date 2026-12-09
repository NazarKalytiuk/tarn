import { open } from "@tauri-apps/plugin-dialog";
import { createSignal, type JSX, Show } from "solid-js";
import { asAppError } from "../ipc";
import { projectState } from "../stores/project";
import { binaryError, chooseTarnBinary, refreshBinaryInfo, tarnBinary } from "../stores/settings";
import Button, { IconButton } from "./atoms/Button";
import { openProjectAtPath } from "./ProjectPicker";

/**
 * Settings: which `tarn` binary Studio runs. Choosing one overrides
 * the binary Studio finds (`TARN_BIN`, the bundled one, `PATH`) and is
 * remembered across sessions.
 */
export default function SettingsPanel(props: { icon: JSX.Element }) {
  const [open_, setOpen] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  async function toggle() {
    if (open_()) {
      setOpen(false);
      return;
    }
    setError(null);
    setOpen(true);
    await refreshBinaryInfo();
  }

  async function apply(path: string | null) {
    try {
      await chooseTarnBinary(path);
      setError(null);
      if (projectState.path) await openProjectAtPath(projectState.path);
    } catch (err) {
      setError(asAppError(err).message);
    }
  }

  async function chooseBinary() {
    const path = await open({ directory: false, multiple: false });
    if (typeof path === "string") await apply(path);
  }

  return (
    <div style={{ position: "relative" }}>
      <IconButton title="Settings" active={open_()} onClick={() => void toggle()}>
        {props.icon}
      </IconButton>
      <Show when={open_()}>
        <div
          style={{
            position: "absolute",
            top: "calc(100% + 4px)",
            right: "0",
            "z-index": 30,
            width: "380px",
            background: "var(--bg-surface)",
            border: "1px solid var(--line-strong)",
            "border-radius": "var(--r-lg)",
            "box-shadow": "0 8px 28px rgba(0,0,0,0.45), 0 0 0 1px rgba(0,0,0,0.2)",
            padding: "12px 14px",
            "font-size": "12.5px",
            color: "var(--fg-primary)",
          }}
        >
          <div style={{ "font-weight": 600, "margin-bottom": "8px" }}>tarn binary</div>
          <Show
            when={tarnBinary()}
            fallback={
              <div style={{ color: "var(--failed)" }}>No tarn binary found.</div>
            }
          >
            {(info) => (
              <>
                <div class="mono" style={{ "overflow-wrap": "anywhere" }}>
                  {info().path}
                </div>
                <div style={{ color: "var(--fg-tertiary)", "margin-top": "2px" }}>
                  {info().version} · {info().chosen ? "chosen in Settings" : "found automatically"}
                </div>
              </>
            )}
          </Show>
          <Show when={error() ?? binaryError()}>
            {(message) => (
              <div
                style={{
                  color: "var(--failed)",
                  "margin-top": "8px",
                  "overflow-wrap": "anywhere",
                }}
              >
                {message()}
              </div>
            )}
          </Show>
          <div style={{ display: "flex", gap: "8px", "margin-top": "12px" }}>
            <Button kind="secondary" size="sm" onClick={() => void chooseBinary()}>
              Choose binary…
            </Button>
            <Show when={tarnBinary()?.chosen}>
              <Button kind="ghost" size="sm" onClick={() => void apply(null)}>
                Use the one Studio finds
              </Button>
            </Show>
          </div>
        </div>
      </Show>
    </div>
  );
}
