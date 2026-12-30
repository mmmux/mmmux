import { Canvas, Text, View, signal, type CanvasRenderingContext2D, type CanvasSize, type KeyEvent } from "nsh";
import { Input } from "nsh/base";
import { Badge, Button, Card } from "../ui/components";
import { neutralTokens, type ThemeMode } from "../ui/tokens";
import {
  encodeKeyEventToTerminalBytes,
  isDetachShortcut,
  resolveVtColor,
  type TerminalBuffer,
} from "../workbench";

const CELL_WIDTH = 7.8;
const CELL_HEIGHT = 17;
const PAD_X = 10;
const PAD_Y = 8;

export interface TerminalCanvasProps {
  sessionId: string;
  kernel: string;
  enrollmentMode?: string;
  buffer: TerminalBuffer;
  attachStatus: "idle" | "attaching" | "approval_hold" | "open" | "closed";
  writerLeaseHeld: boolean;
  lastExternalCommand?: string | null;
  theme: ThemeMode;
  labels: {
    title: string;
    leaseWriter: string;
    leaseReadOnly: string;
    acquireLease: string;
    releaseLease: string;
    detach: string;
    openExternal: string;
    inputPlaceholder: string;
    send: string;
    interrupt: string;
    externalHint: string;
    idleHint: string;
  };
  onAcquireLease: () => void;
  onReleaseLease: () => void;
  onDetach: () => void;
  onOpenExternal: () => void;
  onInput: (text: string) => void;
  onResize: (cols: number, rows: number) => void;
}

/** Pure `<Canvas>` renderer consuming incremental `VtGrid` dirty-row patches. */
export function drawTerminalCanvas(
  cx: Pick<CanvasRenderingContext2D, "fillStyle" | "fillRect" | "fillText" | "font" | "textBaseline">,
  size: CanvasSize,
  buffer: TerminalBuffer,
  theme: ThemeMode,
  writerLeaseHeld: boolean,
) {
  const t = neutralTokens[theme];
  const bg = t.surface;
  cx.fillStyle = bg;
  cx.fillRect(0, 0, size.width, size.height);
  cx.textBaseline = "top";

  const visibleRows = Math.min(buffer.rows, buffer.rowRuns.length);
  for (let row = 0; row < visibleRows; row += 1) {
    const y = PAD_Y + row * CELL_HEIGHT;
    if (y > size.height) break;
    const runs = buffer.rowRuns[row] ?? [];
    for (const run of runs) {
      if (!run.text) continue;
      const x = PAD_X + run.col * CELL_WIDTH;
      const runWidth = Math.max(CELL_WIDTH, run.text.length * CELL_WIDTH);
      const fgRaw = resolveVtColor(run.attrs.fg, theme, true);
      const bgRaw = resolveVtColor(run.attrs.bg, theme, false);
      const fg = run.attrs.inverse ? bgRaw : fgRaw;
      const cellBg = run.attrs.inverse ? fgRaw : bgRaw;

      if (run.attrs.inverse || run.attrs.bg.kind !== "default") {
        cx.fillStyle = cellBg;
        cx.fillRect(x, y, runWidth, CELL_HEIGHT);
      }

      cx.font = `${run.attrs.bold ? "700" : "400"} 12px Menlo`;
      cx.fillStyle = fg;
      cx.fillText(run.text, x, y + 2);

      if (run.attrs.underline) {
        cx.fillStyle = fg;
        cx.fillRect(x, y + CELL_HEIGHT - 2, runWidth, 1);
      }
    }
  }

  if (buffer.cursorVisible) {
    const cxPos = PAD_X + buffer.cursorCol * CELL_WIDTH;
    const cyPos = PAD_Y + buffer.cursorRow * CELL_HEIGHT;
    cx.fillStyle = writerLeaseHeld ? t.brandPrimary : t.textMuted;
    cx.fillRect(cxPos, cyPos + 1, writerLeaseHeld ? CELL_WIDTH : 2, CELL_HEIGHT - 2);
  }
}

export function TerminalCanvas(props: TerminalCanvasProps) {
  const mode = () => props.theme;
  const t = () => neutralTokens[mode()];
  const draft = signal("");

  const handleKeyDown = (e: KeyEvent) => {
    if (isDetachShortcut(e)) {
      if (props.writerLeaseHeld) props.onReleaseLease();
      else props.onDetach();
      return;
    }
    if (!props.writerLeaseHeld) return;
    const bytes = encodeKeyEventToTerminalBytes(e);
    if (bytes) props.onInput(bytes);
  };

  const handleLayout = (width: number, height: number) => {
    const cols = Math.floor((width - PAD_X * 2) / CELL_WIDTH);
    const rows = Math.floor((height - PAD_Y * 2) / CELL_HEIGHT);
    if (cols >= 20 && rows >= 6 && (cols !== props.buffer.cols || rows !== props.buffer.rows)) {
      props.onResize(cols, rows);
    }
  };

  const sendDraft = () => {
    const value = draft();
    if (!props.writerLeaseHeld || !value) return;
    draft.set("");
    props.onInput(`${value}\r`);
  };

  const enrollmentLabel = () =>
    props.enrollmentMode === "bridged_via_hc" ? "bridged_via_hc" : "direct_enrolled";

  return (
    <Card surface="default" padding="sm" theme={mode()}>
      <View class="gap-2.5">
        <View class="flex-row justify-between items-center gap-2 flex-wrap">
          <View class="flex-row items-center gap-1.5 flex-wrap">
            <Text class="text-xs font-semibold" style={{ color: t().textPrimary }}>
              {props.labels.title}
            </Text>
            <Badge label={props.sessionId} tone="neutral" mono theme={mode()} />
            <Badge label={props.kernel} tone="neutral" mono theme={mode()} />
            <Badge label={enrollmentLabel()} tone="neutral" mono theme={mode()} />
            <Badge
              label={`${props.buffer.cols}×${props.buffer.rows}`}
              tone="neutral"
              mono
              theme={mode()}
            />
            <Badge
              label={props.writerLeaseHeld ? props.labels.leaseWriter : props.labels.leaseReadOnly}
              tone={props.writerLeaseHeld ? "working" : "neutral"}
              dot
              theme={mode()}
            />
            {props.buffer.osc7501 ? (
              <Badge
                label={props.buffer.osc7501.status}
                tone={
                  props.buffer.osc7501.status === "blocked"
                    ? "blocked"
                    : props.buffer.osc7501.status === "working"
                      ? "working"
                      : props.buffer.osc7501.status === "done"
                        ? "done"
                        : "neutral"
                }
                dot
                theme={mode()}
              />
            ) : null}
          </View>

          <View class="flex-row items-center gap-1.5 flex-wrap">
            {props.writerLeaseHeld ? (
              <Button
                label={props.labels.releaseLease}
                variant="secondary"
                size="sm"
                theme={mode()}
                onPress={props.onReleaseLease}
              />
            ) : (
              <Button
                label={props.labels.acquireLease}
                variant="primary"
                size="sm"
                theme={mode()}
                onPress={props.onAcquireLease}
              />
            )}
            <Button
              label={props.labels.detach}
              variant="ghost"
              size="sm"
              theme={mode()}
              onPress={props.onDetach}
            />
            <Button
              label={props.labels.openExternal}
              variant="secondary"
              size="sm"
              theme={mode()}
              onPress={props.onOpenExternal}
            />
          </View>
        </View>

        <View
          class="rounded-lg overflow-hidden"
          focusable
          captureKeys={props.writerLeaseHeld ? "all" : "none"}
          onKeyDown={handleKeyDown}
          onLayout={(e) => handleLayout(e.bounds.size.width, e.bounds.size.height)}
          style={{
            height: 290,
            backgroundColor: t().surface,
            borderColor: props.writerLeaseHeld ? t().brandPrimary : t().borderSubtle,
            borderWidth: 1,
          }}
        >
          <Canvas
            testID="terminal-canvas"
            class="flex-1"
            draw={(cx, size) => {
              drawTerminalCanvas(cx, size, props.buffer, mode(), props.writerLeaseHeld);
            }}
          />
        </View>

        {props.attachStatus === "idle" ? (
          <Text class="text-xs" style={{ color: t().textMuted }}>
            {props.labels.idleHint}
          </Text>
        ) : null}

        <View class="flex-row items-center gap-2">
          <View class="flex-1">
            <Input
              value={draft()}
              onChange={(e) => draft.set(e.value)}
              onSubmit={sendDraft}
              disabled={!props.writerLeaseHeld}
              placeholder={props.labels.inputPlaceholder}
              class="rounded-lg px-3 py-1.5 font-mono text-xs"
              style={{
                backgroundColor: t().chrome,
                color: t().textPrimary,
                borderColor: t().borderSubtle,
                borderWidth: 1,
              }}
            />
          </View>
          <Button
            label={props.labels.send}
            variant="primary"
            size="sm"
            disabled={!props.writerLeaseHeld || !draft()}
            theme={mode()}
            onPress={sendDraft}
          />
          <Button
            label={props.labels.interrupt}
            variant="danger"
            size="sm"
            disabled={!props.writerLeaseHeld}
            theme={mode()}
            onPress={() => props.onInput("\x03")}
          />
        </View>

        {props.lastExternalCommand ? (
          <Text class="font-mono text-xs" style={{ color: t().textMuted }}>
            {props.labels.externalHint}: {props.lastExternalCommand}
          </Text>
        ) : null}
      </View>
    </Card>
  );
}
