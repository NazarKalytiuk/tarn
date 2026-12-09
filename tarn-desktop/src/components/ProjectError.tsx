import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { createSignal, Show } from "solid-js";
import { asAppError } from "../ipc";
import type { AppError } from "../ipc/types";
import { chooseTarnBinary } from "../stores/settings";
import Button from "./atoms/Button";
import CodeBlock from "./atoms/CodeBlock";
import StatusDot from "./atoms/StatusDot";

const INSTALL_DOCS = "https://github.com/NazarKalytiuk/tarn#install";

/**
 * Why the project could not be opened. A missing `tarn` gets the
 * install command and a way to point Studio at a binary; any other
 * failure (a file that does not parse, say) is shown as tarn reported
 * it, with a retry.
 */
export default function ProjectError(props: { error: AppError; onRetry: () => void }) {
  const [locateError, setLocateError] = createSignal<string | null>(null);
  const binaryMissing = () =>
    props.error.kind === "binary_not_found" || props.error.kind === "spawn";

  async function locateBinary() {
    const path = await open({ directory: false, multiple: false });
    if (typeof path !== "string") return;
    try {
      await chooseTarnBinary(path);
      setLocateError(null);
      props.onRetry();
    } catch (err) {
      setLocateError(asAppError(err).message);
    }
  }

  return (
    <div
      style={{
        flex: 1,
        display: "flex",
        "align-items": "center",
        "justify-content": "center",
        padding: "40px",
      }}
    >
      <div style={{ width: "460px" }}>
        <div
          style={{
            display: "inline-flex",
            "align-items": "center",
            gap: "8px",
            padding: "4px 10px",
            "border-radius": "11px",
            background: "var(--failed-dim)",
            color: "var(--failed)",
            "font-size": "11.5px",
            "font-weight": 600,
            "letter-spacing": "0.04em",
            "text-transform": "uppercase",
            "margin-bottom": "14px",
          }}
        >
          <StatusDot status="failed" size={7} />
          {binaryMissing() ? "Binary not found" : "Could not open the project"}
        </div>
        <div
          style={{
            "font-size": "20px",
            "font-weight": 600,
            color: "var(--fg-primary)",
            "letter-spacing": "-0.01em",
            "margin-bottom": "6px",
          }}
        >
          <Show when={binaryMissing()} fallback="tarn could not list this project's tests.">
            Tarn Studio couldn't find the <span class="mono">tarn</span> binary.
          </Show>
        </div>
        <div
          style={{
            "font-size": "13.5px",
            color: "var(--fg-secondary)",
            "line-height": 1.55,
            "margin-bottom": "22px",
            "white-space": "pre-wrap",
            "overflow-wrap": "anywhere",
          }}
        >
          <Show
            when={binaryMissing()}
            fallback={<span class="mono">{props.error.message}</span>}
          >
            Studio shells out to the CLI to run tests. Install it, or point Studio at an
            existing binary.
          </Show>
        </div>
        <Show when={binaryMissing()}>
          <CodeBlock
            title="install"
            tokens={[
              { t: "p", v: "$ " },
              {
                t: "s",
                v: "curl -fsSL https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/install.sh | sh",
              },
            ]}
            style={{ "margin-bottom": "12px" }}
          />
        </Show>
        <Show when={locateError()}>
          <div style={{ "font-size": "12.5px", color: "var(--failed)", "margin-top": "8px" }}>
            {locateError()}
          </div>
        </Show>
        <div style={{ display: "flex", gap: "8px", "margin-top": "16px" }}>
          <Show
            when={binaryMissing()}
            fallback={
              <Button kind="primary" size="md" onClick={props.onRetry}>
                Retry
              </Button>
            }
          >
            <Button kind="primary" size="md" onClick={() => void locateBinary()}>
              Locate binary…
            </Button>
            <Button kind="secondary" size="md" onClick={() => void openUrl(INSTALL_DOCS)}>
              Open install docs
            </Button>
          </Show>
        </div>
      </div>
    </div>
  );
}
