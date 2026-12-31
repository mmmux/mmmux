import { Text, View } from "nsh";
import { Button as BaseButton, Switch as BaseSwitch } from "nsh/base";
import type { JSX } from "nsh";
import { translate, type Language, type MessageKey } from "../i18n";
import { neutralTokens, type ThemeMode } from "./tokens";

export type ButtonVariant = "primary" | "secondary" | "ghost" | "danger";
export type ButtonSize = "sm" | "md";
export type SwitchTone = "brand" | "danger";
export type CardSurface = "default" | "subtle";
export type CardPadding = "sm" | "md";
export type BadgeTone = "neutral" | "working" | "done" | "blocked" | "alert";

export interface ButtonProps {
  label: string;
  onPress: () => void;
  variant?: ButtonVariant;
  size?: ButtonSize;
  loading?: boolean;
  disabled?: boolean;
  theme?: ThemeMode;
  minHeight?: number;
  horizontalPadding?: number;
  singleLine?: boolean;
  accessibilityLabel?: string;
  testID?: string;
}

/** Standard Button. Brand green fill appears ONLY on `variant="primary"`. */
export function Button(props: ButtonProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const variant = () => props.variant ?? "secondary";
  const size = () => props.size ?? "md";
  const inactive = () => Boolean(props.disabled || props.loading);

  const bg = () => {
    switch (variant()) {
      case "primary":
        return t().brandPrimary;
      case "danger":
        return t().status.alert;
      case "ghost":
        return "transparent";
      case "secondary":
      default:
        return t().raised;
    }
  };

  const fg = () => {
    switch (variant()) {
      case "primary":
      case "danger":
        return t().brandOnPrimary;
      case "ghost":
        return t().textSecondary;
      case "secondary":
      default:
        return t().textPrimary;
    }
  };

  const borderColor = () => {
    switch (variant()) {
      case "primary":
        return t().brandPrimary;
      case "danger":
        return t().status.alert;
      case "ghost":
        return "transparent";
      case "secondary":
      default:
        return t().borderSubtle;
    }
  };

  return (
    <BaseButton
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      disabled={inactive()}
      onPress={() => {
        if (!inactive()) props.onPress();
      }}
      class={
        size() === "sm"
          ? "rounded-lg px-3 py-1.5 items-center justify-center active:opacity-80"
          : "rounded-xl px-4 py-2.5 items-center justify-center active:opacity-80"
      }
      style={{
        minHeight: props.minHeight ?? (size() === "sm" ? 32 : 42),
        paddingHorizontal: props.horizontalPadding,
        width: props.singleLine ? "max-content" : undefined,
        flexShrink: props.singleLine ? 0 : undefined,
        backgroundColor: bg(),
        borderColor: borderColor(),
        borderWidth: 1,
        opacity: inactive() ? 0.5 : 1,
      }}
    >
      <Text
        class={size() === "sm" ? "text-xs font-semibold" : "text-sm font-semibold"}
        style={{ color: fg(), numberOfLines: props.singleLine ? 1 : undefined }}
      >
        {props.loading ? `${props.label}…` : props.label}
      </Text>
    </BaseButton>
  );
}

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  tone?: SwitchTone;
  label?: string;
  description?: string;
  accessibilityLabel?: string;
  theme?: ThemeMode;
  testID?: string;
}

/** Standard Switch with neutral chrome and brand or danger active indicator. */
export function Switch(props: SwitchProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const activeColor = () => (props.tone === "danger" ? t().status.alert : t().brandPrimary);

  const toggle = (
    <BaseSwitch
      testID={props.testID}
      checked={props.checked}
      disabled={Boolean(props.disabled)}
      accessibilityLabel={props.accessibilityLabel ?? props.label ?? "Toggle"}
      onChange={(e) => {
        if (!props.disabled) props.onChange(e.checked);
      }}
      trackClass="w-11 h-6 rounded-full p-0.5 justify-center"
      trackStyle={{
        backgroundColor: props.checked ? activeColor() : t().inputEdge,
        opacity: props.disabled ? 0.5 : 1,
      }}
      thumbClass="w-5 h-5 rounded-full"
      thumbStyle={{
        backgroundColor: t().surface,
        transform: [{ translateX: props.checked ? 20 : 0 }],
      }}
    />
  );

  if (!props.label && !props.description) {
    return toggle;
  }

  return (
    <View
      class="flex-row justify-between items-center gap-3 p-3.5 rounded-xl"
      style={{
        backgroundColor: t().surface,
        borderColor: t().borderSubtle,
        borderWidth: 1,
      }}
    >
      <View class="flex-1 gap-0.5">
        {props.label ? (
          <Text class="text-sm font-semibold" style={{ color: t().textPrimary }}>
            {props.label}
          </Text>
        ) : null}
        {props.description ? (
          <Text class="text-xs" style={{ color: t().textMuted }}>
            {props.description}
          </Text>
        ) : null}
      </View>
      {toggle}
    </View>
  );
}

export interface CardProps {
  surface?: CardSurface;
  padding?: CardPadding;
  interactive?: boolean;
  onPress?: () => void;
  theme?: ThemeMode;
  testID?: string;
  children?: JSX.Element;
}

/** Pure neutral container with hairline border; zero colored borders or tinted fills. */
export function Card(props: CardProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const padClass = () => (props.padding === "sm" ? "p-3" : "p-4");
  const style = () => ({
    backgroundColor: props.surface === "subtle" ? t().chrome : t().surface,
    borderColor: t().borderSubtle,
    borderWidth: 1,
  });

  if (props.interactive || props.onPress) {
    return (
      <View
        testID={props.testID}
        role="button"
        onPress={props.onPress}
        class={`rounded-xl gap-2 active:opacity-90 ${padClass()}`}
        style={style()}
      >
        {props.children}
      </View>
    );
  }

  return (
    <View testID={props.testID} class={`rounded-xl gap-2 ${padClass()}`} style={style()}>
      {props.children}
    </View>
  );
}

export interface BadgeProps {
  label: string;
  tone?: BadgeTone;
  dot?: boolean;
  mono?: boolean;
  singleLine?: boolean;
  theme?: ThemeMode;
  testID?: string;
}

/** Compact pill. ONLY component permitted to carry `<= 10%` status soft tints. */
export function Badge(props: BadgeProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const tone = () => props.tone ?? "neutral";

  const colors = () => {
    switch (tone()) {
      case "working":
        return { bg: t().status.workingSoft, fg: t().status.working };
      case "done":
        return { bg: t().status.doneSoft, fg: t().status.done };
      case "blocked":
        return { bg: t().status.blockedSoft, fg: t().status.blocked };
      case "alert":
        return { bg: t().status.alertSoft, fg: t().status.alert };
      case "neutral":
      default:
        return { bg: t().raised, fg: t().textSecondary };
    }
  };

  return (
    <View
      testID={props.testID}
      class="flex-row items-center gap-1.5 rounded-full px-2 py-0.5"
      style={{ backgroundColor: colors().bg, maxWidth: props.singleLine ? "100%" : undefined }}
    >
      {props.dot ? (
        <View
          class="rounded-full"
          style={{ width: 6, height: 6, backgroundColor: colors().fg }}
        />
      ) : null}
      <Text
        class={props.mono ? "font-mono text-xs font-medium" : "text-xs font-medium"}
        style={{ color: colors().fg, numberOfLines: props.singleLine ? 1 : undefined, flexShrink: 1 }}
      >
        {props.label}
      </Text>
    </View>
  );
}

export interface ApprovalCardProps {
  approvalId?: string;
  gateKind: string;
  deviceName: string;
  sessionLabel: string;
  riskLevel?: "low" | "medium" | "high";
  summary?: string | null;
  targetFolder?: string | null;
  expiresInSec: number;
  options?: string[];
  paused?: boolean;
  busy?: boolean;
  focused?: boolean;
  theme?: ThemeMode;
  labels?: {
    allowOnce?: string;
    trustFolder?: string;
    deny?: string;
    expired?: string;
  };
  onApprove: () => void;
  onDeny: () => void;
  onTrustFolder?: () => void;
  onSelectOption?: (index: number) => void;
}

/** Unified Decision Gate & Tier-3 approval card built strictly from neutral tokens. */
export function ApprovalCard(props: ApprovalCardProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const expired = () => props.expiresInSec <= 0;
  const allowDisabled = () => Boolean(props.busy || expired() || props.paused);
  const denyDisabled = () => Boolean(props.busy || expired());
  const riskTone = (): BadgeTone =>
    props.riskLevel === "high" ? "alert" : props.riskLevel === "medium" ? "blocked" : "neutral";

  return (
    <View
      testID={props.approvalId ? `approval-card-${props.approvalId}` : undefined}
      class="flex-row rounded-xl overflow-hidden"
      style={{
        backgroundColor: t().surface,
        borderColor: t().borderSubtle,
        borderWidth: 1,
      }}
    >
      <View
        style={{
          width: props.focused ? 3 : 2,
          backgroundColor: t().status.blockedAmber,
        }}
      />
      <View class="flex-1 p-3.5 gap-2.5">
        <View class="flex-row justify-between items-center gap-2 flex-wrap">
          <View class="flex-row items-center gap-1.5 flex-wrap">
            <Badge label={props.gateKind} tone="blocked" dot theme={mode()} />
            {props.riskLevel ? (
              <Badge label={props.riskLevel} tone={riskTone()} theme={mode()} />
            ) : null}
            <Text class="font-mono text-xs" style={{ color: t().textSecondary }}>
              {props.deviceName}
            </Text>
          </View>
          <Badge
            label={expired() ? (props.labels?.expired ?? "Expired") : `${props.expiresInSec}s`}
            tone={expired() ? "neutral" : "blocked"}
            mono
            theme={mode()}
          />
        </View>

        <View class="gap-0.5">
          <Text class="text-sm font-semibold" style={{ color: t().textPrimary }}>
            {props.sessionLabel}
          </Text>
          {props.summary ? (
            <Text class="text-xs" style={{ color: t().textSecondary }}>
              {props.summary}
            </Text>
          ) : null}
          {props.targetFolder ? (
            <Text class="font-mono text-xs" style={{ color: t().textMuted }}>
              {props.targetFolder}
            </Text>
          ) : null}
        </View>

        {props.options?.length && props.onSelectOption ? (
          <View class="flex-row gap-2 flex-wrap">
            {props.options.map((opt, idx) => (
              <Button
                label={opt}
                variant="secondary"
                size="sm"
                minHeight={36}
                disabled={allowDisabled()}
                theme={mode()}
                onPress={() => props.onSelectOption?.(idx)}
              />
            ))}
          </View>
        ) : null}

        <View class="flex-row gap-2 flex-wrap">
          <Button
            label={props.labels?.allowOnce ?? "Allow Once"}
            variant="primary"
            size="sm"
            minHeight={48}
            singleLine
            disabled={allowDisabled()}
            theme={mode()}
            onPress={props.onApprove}
          />
          {props.onTrustFolder ? (
            <Button
              label={props.labels?.trustFolder ?? "Trust Folder"}
              variant="secondary"
              size="sm"
              minHeight={48}
              singleLine
              disabled={allowDisabled() || !props.targetFolder}
              theme={mode()}
              onPress={props.onTrustFolder}
            />
          ) : null}
          <Button
            label={props.labels?.deny ?? "Deny"}
            variant="danger"
            size="sm"
            minHeight={48}
            singleLine
            disabled={denyDisabled()}
            theme={mode()}
            onPress={props.onDeny}
          />
        </View>
      </View>
    </View>
  );
}

export interface SessionRowProps {
  sessionId: string;
  title: string;
  kernel: string;
  enrollmentMode?: string;
  deviceLabel?: string;
  agentKind?: string | null;
  status: string;
  language: Language;
  summary?: string | null;
  depth?: number;
  selected?: boolean;
  edgeLabel?: string | null;
  attachLabel?: string;
  theme?: ThemeMode;
  onSelect: () => void;
  onAttach?: () => void;
}

function sessionStatusBadge(status: string): { tone: BadgeTone; key: MessageKey } {
  switch (status.trim().toLowerCase()) {
    case "blocked":
    case "needs_input":
    case "waiting_approval":
      return { tone: "blocked", key: "wbStatusPending" };
    case "working":
    case "running":
    case "active":
      return { tone: "working", key: "wbRadarWorking" };
    case "done":
    case "completed":
    case "settled":
      return { tone: "done", key: "wbRadarDone" };
    case "failed":
    case "error":
      return { tone: "alert", key: "wbStatusFailed" };
    default:
      return { tone: "neutral", key: "wbRadarIdle" };
  }
}

export function SessionStatusBadge(props: { status: string; language: Language; theme: ThemeMode }) {
  const status = () => sessionStatusBadge(props.status);
  return (
    <View style={{ flexShrink: 0 }}>
      <Badge label={translate(props.language, status().key)} tone={status().tone} dot singleLine theme={props.theme} />
    </View>
  );
}

export function kernelDisplayLabel(kernel: string): string {
  switch (kernel.trim().toLowerCase()) {
    case "herdr_core":
    case "hc":
      return "hc";
    case "rex":
      return "rex";
    case "tmux":
      return "tmux";
    case "mm_native":
    case "mm-native":
      return "mm_native";
    default:
      return kernel;
  }
}

/** Unified list/tree row for Left Radar, SessionGraph, and Inspector views. */
export function SessionRow(props: SessionRowProps) {
  const mode = () => props.theme ?? "light";
  const t = () => neutralTokens[mode()];
  const indent = () => Math.max(0, Math.min(props.depth ?? 0, 8)) * 14;
  const enrollmentLabel = () =>
    props.enrollmentMode === "bridged_via_hc" ? "bridged_via_hc" : "direct_enrolled";

  return (
    <View
      style={{ paddingLeft: indent() }}
      testID={`session-row-${props.sessionId}`}
    >
      <View
        class="flex-row rounded-xl overflow-hidden"
        style={{
          backgroundColor: props.selected ? t().raised : t().surface,
          borderColor: props.selected ? t().borderStrong : t().borderSubtle,
          borderWidth: 1,
        }}
      >
        <View
          style={{
            width: 3,
            backgroundColor: props.selected ? t().brandPrimary : "transparent",
          }}
        />
        <View
          role="button"
          onPress={props.onSelect}
          class="flex-1 px-2.5 py-2 gap-1.5"
        >
          <View class="flex-row justify-between items-center gap-2">
            <View class="flex-1 gap-0.5" style={{ flexShrink: 1, minWidth: 0 }}>
              <Text class="text-xs font-semibold" style={{ color: t().textPrimary, numberOfLines: 2 }}>
                {props.title}
              </Text>
              <Text class="font-mono text-xs" style={{ color: t().textMuted, numberOfLines: 1, textOverflow: "ellipsis-middle" }}>
                {[props.sessionId, props.deviceLabel, props.agentKind].filter(Boolean).join(" · ")}
              </Text>
            </View>
            <SessionStatusBadge status={props.status} language={props.language} theme={mode()} />
          </View>

          <View class="flex-row items-center gap-1.5 flex-wrap">
            <Badge label={kernelDisplayLabel(props.kernel)} tone="neutral" mono theme={mode()} />
            <Badge label={enrollmentLabel()} tone="neutral" mono theme={mode()} />
            {props.edgeLabel ? (
              <Badge label={props.edgeLabel} tone="neutral" mono theme={mode()} />
            ) : null}
          </View>

          {props.summary ? (
            <Text class="text-xs" style={{ color: t().textSecondary }}>
              {props.summary}
            </Text>
          ) : null}
        </View>
        {props.onAttach ? (
          <View class="justify-center pr-2">
            <Button
              label={props.attachLabel ?? "Attach"}
              variant="ghost"
              size="sm"
              minHeight={28}
              theme={mode()}
              onPress={props.onAttach}
            />
          </View>
        ) : null}
      </View>
    </View>
  );
}
