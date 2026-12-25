import { style, systemColor } from 'one'
import { column, fill, quietScroll, row, scrollX, singleLine, textSize } from '~/interface/layout'
import { OverflowStrip } from '~/interface/OverflowStrip'
import { memo, useEffect, useMemo, useState, type ComponentProps, type ReactNode } from "react";
import { useLatestRef } from "./useStableCallback";
import { Dialog } from "~/ui/Dialog";
import { DialogField } from "~/ui/DialogField";
import type { WorkspaceMenuItem } from "./WorkspaceMenu";
import { MachineAdmissionNotice } from "./mobile/MachineStatusIndicators";
import { MachineChip } from "./mobile/MachineChip";
import {
  effortOptionsForAgent,
  hasAccountLaunchTargets,
  launchTargetOptions,
  modelOptionsForAgent,
  preferredAccountTarget,
  smartRoutingLaunchTargets,
  smartRoutingTargetId,
} from "~/features/tm/spawnModel";
import {
  axisOptions,
  compactRouteSummary,
  constrainLaunchSelection,
  resolveLaunchSelection,
} from "~/features/tm/launchSelection";
import type { LaunchSelection } from "~/features/tm/launchSelection";
import type {
  AgentLaunchTargetOption,
  AgentSpawnKind,
} from "~/features/tm/types";
import { MOBILE_CREATE_SHEET } from "./createSheetPresentation";
import { FolderBrowser } from "./FolderBrowser";
import {
  NativeActionRow,
  NativeChoice,
  NativeDisclosure,
  NativeForm,
  NativeNote,
  NativePair,
  NativeSection,
  NativeSlider,
  NativeTextField,
  NativeToggle,
} from "~/ui/NativeChoice";
import { LaunchModelColumns } from "./LaunchModelColumns";
import { LaunchFallbackStack } from "./LaunchFallbackStack";
import { useLaunchWhoModePref, writeLaunchWhoModePref } from "./mobile/launchWhoModePref";
import { useNewChatAdvancedPref, writeNewChatAdvancedPref } from "./newChatAdvancedPref";
import { LaunchWhoPicker } from "./LaunchWhoPicker";
import {
  compactEffortLabel,
  groupMembersPreview,
  newFallbackId,
  orderedEffortLevels,
  suggestedNextFallback,
  type WhoFallbackEntry,
  type WhoMode,
} from "~/features/tm/launchWho";
import { recordSpawnMachineUse, useSpawnMachineRecents } from "~/features/tm/spawnMachineRecents";
import { machineLaunchNotice, orderMachineCards, type MachineCardOption, type MachineLaunchNotice } from "~/features/launch/machinePicker";
import { IS_MACOS } from "~/features/tm/platform";
import type { ApiAgent, ApiAgentCatalog, ApiExecutionTarget, ApiHandoffFidelity } from "~/features/tm/api";
import type { HandoffMode } from "./mobile/overview/constants";
import { confirmSessionSpeed } from './SessionSpeedMark'
import { checkoutChoices, checkoutSelection, chooseCheckout, shortRef, type LaunchCheckout } from '~/features/launch/launchCheckout'

const COMPACT_AT_STEP_TOKENS = 50_000;
const COMPACT_AT_MIN_TOKENS = 100_000;

const messageInput = style({
  flex: 1,
  minWidth: 0,
  minHeight: 76,
  maxHeight: 200,
  padding: '9px 10px',
  border: 0,
  outline: 0,
  backgroundColor: 'transparent',
  color: 'var(--color12)',
  fontFamily: 'var(--f-family)',
  fontSize: 14,
  lineHeight: '20px',
  fieldSizing: 'content',
})

const edgeScroll = style(scrollX, quietScroll)
const EDGE_OUTSET = 16
const edgeFadeBox = { marginInline: -EDGE_OUTSET }
// the sheet's header row already carries the form's leading inset; the scroller's
// outset (16) is given back so a chip's edge sits on the rows' leading edge.
const edgeScrollContent = style(row, {
  paddingRight: 16,
  paddingLeft: 16,
  gap: 8,
  alignItems: 'center',
})


// Smart routing leads the account choice as if it were an account; it is not a
// real launch target.
const SMART_ROUTING_TARGET_ID = "smart-routing";

function EdgeScroll({ children }: { children: ReactNode }) {
  return (
    <OverflowStrip fade={EDGE_OUTSET} style={edgeFadeBox}>
      <div {...edgeScroll}>
        <div {...edgeScrollContent}>{children}</div>
      </div>
    </OverflowStrip>
  );
}

// the iPhone sheet's machine row: the dashboard's machine chips behind an Auto chip. Auto leaves the
// choice to placement; a machine with no checkout of the project is a dimmed, unpressable chip.
const SESSION_MACHINE_TARGET = "__session-machine__";

function MachinePicker({
  machines,
  selectedMachineId,
  auto,
  onMachineChange,
}: {
  machines: MachineCardOption[];
  selectedMachineId?: string;
  auto: boolean;
  onMachineChange?: (id: string | undefined) => void;
}) {
  return (
    <EdgeScroll>
      <MachineChip
        machine={{ label: "Auto" }}
        selected={auto}
        flat
        onPress={() => onMachineChange?.(undefined)}
        description="Lets placement choose the machine"
      />
      {machines.map((machine) => (
        <MachineChip
          key={machine.id}
          machine={machine}
          selected={!auto && machine.id === selectedMachineId}
          flat
          disabled={machine.disabled}
          onPress={() => onMachineChange?.(machine.id)}
          description={machine.detail}
        />
      ))}
    </EdgeScroll>
  );
}

const NewSessionDialogView = memo(function NewSessionDialog({
  open,
  catalog,
  agent,
  model,
  effort,
  harness,
  serviceTier = 'default',
  speedOptions,
  approval,
  approvalOptions,
  compactAt,
  compactWindow,
  creating,
  error,
  profiles = [],
  profilesError,
  selectedProfileId,
  createTree = false,
  canCreateTree = false,
  checkout,
  branch = "",
  path = "",
  smartRoutingResetKey,
  launchContext = "fresh",
  hasSource = false,
  presetProvider = false,
  sourceSlug,
  child = false,
  onLaunchContextChange,
  task,
  taskOptions = [],
  onTaskChange,
  effortLevel,
  onEffortLevelChange,
  fallbacks = [],
  onFallbacksChange,
  handoffMode,
  onHandoffModeChange,
  launchTargets = launchTargetOptions(catalog),
  selectedLaunchTargetId: selectedLaunchTargetIdProp,
  onLaunchTargetChange,
  onProfileChange,
  workspaceId,
  workspaces,
  onWorkspaceSelect,
  machines,
  machineNotice,
  selectedMachineId,
  autoMachine = false,
  onMachineChange,
  executionLocalLabel,
  executionTargets,
  selectedExecutionTargetId,
  onExecutionTargetChange,
  onOpenChange,
  onClosed,
  onAgentChange,
  onModelChange,
  onEffortChange,
  onHarnessChange,
  onSpeedChange,
  onApprovalChange,
  onCompactAtChange,
  onCreateTreeChange,
  onBranchChange,
  onPathChange,
  onCreate,
}: {
  open: boolean;
  catalog: ApiAgentCatalog;
  agent: AgentSpawnKind;
  model?: string;
  effort?: string;
  harness?: string;
  serviceTier?: string;
  speedOptions: { id: string; label: string }[];
  approval?: string;
  approvalOptions: { id: string; label: string }[];
  // tokens chosen by the user; undefined keeps the runner's configured limit
  compactAt?: number;
  compactWindow?: { max_compact_at: number; compact_at: number } | null;
  creating: boolean;
  error?: string;
  profiles?: ApiAgent[];
  profilesError?: string;
  selectedProfileId?: string;
  workspaceId?: string;
  workspaces?: WorkspaceMenuItem[];
  // no workspace exists yet, so the phone explains how to add one instead of offering a launch.
  onWorkspaceSelect?: (id: string) => void;
  createTree?: boolean;
  canCreateTree?: boolean;
  checkout?: LaunchCheckout;
  branch?: string;
  path?: string;
  smartRoutingResetKey?: string;
  launchContext?: "fresh" | ApiHandoffFidelity;
  hasSource?: boolean;
  // the sheet opens on a chosen provider, so the remembered Group mode does not apply
  presetProvider?: boolean;
  sourceSlug?: string;
  // a child launches under its source chat rather than handing it off
  child?: boolean;
  onLaunchContextChange?: (context: "fresh" | ApiHandoffFidelity) => void;
  task?: string;
  taskOptions?: { id: string; label: string }[];
  onTaskChange?: (id: string | undefined) => void;
  effortLevel?: string;
  onEffortLevelChange?: (effort: string | undefined) => void;
  fallbacks?: readonly WhoFallbackEntry[];
  onFallbacksChange?: (entries: WhoFallbackEntry[]) => void;
  handoffMode?: HandoffMode;
  onHandoffModeChange?: (mode: HandoffMode) => void;
  launchTargets?: AgentLaunchTargetOption[];
  selectedLaunchTargetId?: string;
  onLaunchTargetChange?: (target: AgentLaunchTargetOption) => void;
  onProfileChange?: (id: string | undefined) => void;
  // the network machines this session can run on
  machines?: MachineCardOption[];
  machineNotice?: MachineLaunchNotice & { label?: string };
  selectedMachineId?: string;
  // no machine chosen: placement picks one
  autoMachine?: boolean;
  onMachineChange?: (id: string | undefined) => void;
  // where the shell runs besides the session's machine, from the catalog. the choice
  // renders only when the catalog names targets; undefined selection is the session machine.
  executionLocalLabel?: string;
  executionTargets?: ApiExecutionTarget[];
  selectedExecutionTargetId?: string;
  onExecutionTargetChange?: (id: string | undefined) => void;
  onOpenChange: (open: boolean) => void;
  onClosed?: () => void;
  onAgentChange: (agent: AgentSpawnKind) => void;
  // a model of another provider names that provider
  onModelChange: (model: string | undefined, provider?: AgentSpawnKind) => void;
  onEffortChange: (effort: string | undefined) => void;
  onHarnessChange?: (harness: string | undefined) => void;
  onSpeedChange: (speed: string) => void;
  onApprovalChange: (approval: string) => void;
  onCompactAtChange?: (tokens: number | undefined) => void;
  onCreateTreeChange?: (createTree: boolean) => void;
  onBranchChange?: (branch: string) => void;
  onPathChange?: (path: string) => void;
  onCreate: (message: string) => void;
}) {
  const machineRecents = useSpawnMachineRecents();
  // Smart Routing: collapse every per-account Claude/Codex row into a
  // single provider row that spawns with NO pinned account, so the daemon auto-routes
  // across healthy accounts and fails over the rate-limited ones. Off reveals the
  // individual accounts to pin one. Only meaningful when there are account targets.
  const [smartRouting, setSmartRouting] = useState(true);
  const hasAccounts = hasAccountLaunchTargets(launchTargets);
  const smartActive = smartRouting && hasAccounts;
  const displayedTargets = smartActive
    ? smartRoutingLaunchTargets(launchTargets)
    : launchTargets;
  const fallbackLaunchTargetId =
    displayedTargets.find((target) => target.agent === agent && !target.account && !target.customAgent)?.id
    ?? displayedTargets.find((target) => target.agent === agent)?.id
    ?? displayedTargets[0]?.id
    ?? agent;
  const requestedRawId = selectedLaunchTargetIdProp ?? fallbackLaunchTargetId;
  const requestedLaunchTargetId = smartActive
    ? smartRoutingTargetId(requestedRawId)
    : requestedRawId;
  const selectedLaunchTarget =
    displayedTargets.find((target) => target.id === requestedLaunchTargetId)
    ?? displayedTargets.find((target) => target.id === fallbackLaunchTargetId)
    ?? displayedTargets[0];
  const selectedLaunchTargetId = selectedLaunchTarget?.id ?? requestedLaunchTargetId;
  const providerLaunchTargets = launchTargets.filter(
    (target) => target.kind === "agent" && !target.customAgent,
  );
  const selectedProviderAccountTargets = launchTargets.filter(
    (target) => target.kind === "account" && target.agent === agent,
  );
  const groupLaunchTargets = launchTargets.filter((target) => target.kind === "group");
  const rememberedWhoMode = useLaunchWhoModePref();
  const [whoModeOverride, setWhoModeOverride] = useState<WhoMode | undefined>(undefined);
  const [message, setMessage] = useState("");
  const [browsingFolder, setBrowsingFolder] = useState(false);
  const advancedOpen = useNewChatAdvancedPref();
  const customSelected = !!selectedLaunchTarget?.customAgent;
  const groupSelected = selectedLaunchTarget?.kind === "group";
  const runnerSelected = selectedLaunchTarget?.kind === "runner";
  const hasGroups = groupLaunchTargets.length > 0;
  const hasAgents = profiles.length > 0;
  const whoPreset = hasSource || presetProvider;
  const defaultWhoMode: WhoMode = !whoPreset && rememberedWhoMode === "group" && hasGroups ? "group" : "model";
  const activeWhoMode: WhoMode = whoModeOverride ?? (groupSelected && hasGroups ? "group" : defaultWhoMode);
  const inFallbackMode = fallbacks.length > 1;
  const hasHandoff = launchContext !== "fresh";
  const modelOptions = modelOptionsForAgent(catalog, agent);
  const effortOptions = effortOptionsForAgent(catalog, agent, model);
  // a configured launch alias pins its own model and effort (via its config env),
  // so the per-agent launch controls don't apply to it.
  const showLaunchControls = !inFallbackMode && agent !== "shell" && !customSelected
    && activeWhoMode === "model";
  const showRecipeControls = showLaunchControls && !groupSelected && !runnerSelected;
  const launchSelection: LaunchSelection = {
    machineId: selectedMachineId || "local",
    providerId: agent,
    harnessId: harness,
    modelId: model,
    accountId: smartActive ? undefined : selectedLaunchTarget?.account,
    accountStrategy: smartActive ? "smart" : "explicit",
    reasoning: effort,
  };
  const launchResolution = showRecipeControls
    ? resolveLaunchSelection(catalog, constrainLaunchSelection(catalog, launchSelection))
    : undefined;
  const recommendedRoute = launchResolution?.status === "unsupported"
    ? undefined
    : launchResolution?.candidates[0];
  const recommendedSummary = compactRouteSummary(recommendedRoute);
  const routeStatus = launchResolution?.status;
  const routeStatusMessage = routeStatus === "unsupported"
    ? (launchResolution?.reason || "No launch route supports these settings. Choose another provider, model, or account.")
    // an unprobed route is the daemon's bookkeeping, not something to warn a person about
    : routeStatus === "degraded"
      ? (launchResolution?.reason ?? recommendedSummary.reason)
      : undefined;
  const harnessOptions = axisOptions(catalog, launchSelection, "harness");
  const showHarnessRow = showRecipeControls && (
    harnessOptions.length > 1
    || (!!harness && !harnessOptions.some((option) => option.id === harness))
  );
  const canCreate = !creating
    && machineNotice?.status !== 'deny'
    && (!createTree || branch.trim().length > 0)
    && (!showRecipeControls || launchResolution?.status !== "unsupported");
  const orderedMachines = useMemo(
    () => orderMachineCards(machines ?? [], machineRecents),
    [machineRecents, machines],
  );
  const createActionLabel = hasHandoff ? "Handoff" : handoffMode === "replace" ? "Replace" : "Create";
  const creatingActionLabel = hasHandoff ? "Handing off…" : "Creating…";
  useEffect(() => {
    setSmartRouting(true);
    setWhoModeOverride(undefined);
  }, [open, smartRoutingResetKey]);

  useEffect(() => {
    if (open) setMessage("");
  }, [open]);

  // align the underlying spawn target with the device's remembered Who mode
  // on fresh New Chat opens when no explicit override was set yet.
  useEffect(() => {
    if (!open || whoPreset || whoModeOverride || inFallbackMode) return;
    if (defaultWhoMode === "group" && hasGroups && !groupSelected) {
      selectLaunchTarget(groupLaunchTargets[0]);
    }
  }, [open, whoPreset, whoModeOverride, inFallbackMode, defaultWhoMode, hasGroups, groupSelected]);

  // discard an account choice when switching machines resets smart routing.
  useEffect(() => {
    if (!open || !smartRouting || !selectedLaunchTargetIdProp) return;
    const rawTarget = launchTargets.find((target) => target.id === selectedLaunchTargetIdProp);
    if (rawTarget?.kind !== "account") return;
    const provider = launchTargets.find(
      (target) => target.kind === "agent" && target.agent === rawTarget.agent,
    );
    if (provider) selectLaunchTarget(provider);
  }, [launchTargets, open, selectedLaunchTargetIdProp, smartRouting]);

  function selectLaunchTarget(target: AgentLaunchTargetOption) {
    if (onLaunchTargetChange) {
      onLaunchTargetChange(target);
    } else {
      onAgentChange(target.agent);
    }
  }

  // smart routing on → collapse onto the provider row, so the spawn pins no account
  // and the daemon routes across the healthy ones.
  function chooseSmartRouting() {
    setSmartRouting(true);
    if (!hasAccounts) return;
    const provider = selectedLaunchTarget?.agent ?? agent;
    const collapsed = smartRoutingLaunchTargets(launchTargets).find(
      (target) => target.kind === "agent" && target.agent === provider,
    );
    if (collapsed) selectLaunchTarget(collapsed);
  }

  // picking a real account is what turns smart routing off — it pins that account.
  function chooseAccountTarget(target: AgentLaunchTargetOption) {
    setSmartRouting(false);
    selectLaunchTarget(target);
  }

  // a recipe change returns account routing to Smart; an account picked
  // afterwards is the one that launches.
  function changeModel(model: string | undefined) {
    setSmartRouting(true);
    onModelChange(model);
  }
  function changeEffort(effort: string | undefined) {
    setSmartRouting(true);
    onEffortChange(effort);
  }
  function changeHarness(harness: string | undefined) {
    setSmartRouting(true);
    onHarnessChange?.(harness);
  }

  // web/desktop still shows the switch (its target list collapses the accounts away
  // when smart routing is on, so there is no account chip to pick instead). turning it
  // off pins the provider's default account, same as picking that chip on mobile.
  function toggleSmartRouting() {
    if (!smartRouting) {
      chooseSmartRouting();
      return;
    }
    const pinned = preferredAccountTarget(launchTargets, selectedLaunchTarget?.agent ?? agent);
    if (pinned) {
      chooseAccountTarget(pinned);
      return;
    }
    setSmartRouting(false);
  }

  const accountChoices: { value: string; label: string; disabled?: boolean }[] = [
    { value: SMART_ROUTING_TARGET_ID, label: "Smart" },
    ...selectedProviderAccountTargets.map((item) => ({
      value: item.id,
      label: item.account ? `${item.account.charAt(0).toUpperCase()}${item.account.slice(1)}` : item.label,
      disabled: item.available === false,
    })),
  ];
  const pickAccount = (id: string) => {
    const target = selectedProviderAccountTargets.find((item) => item.id === id);
    if (target) chooseAccountTarget(target);
    else chooseSmartRouting();
  };
  const accountSelection = smartRouting ? SMART_ROUTING_TARGET_ID : selectedLaunchTargetId;
  const profileRow = hasAgents ? (
    <NativeChoice
      label="Profile"
      options={[
        { value: "", label: "Default" },
        ...profiles.map((profile) => ({ value: profile.id, label: profile.presentation.label || profile.name })),
      ]}
      selection={selectedProfileId ?? ""}
      onSelect={(id) => onProfileChange?.(id || undefined)}
      menu
    />
  ) : null;
  const harnessRow = (
    <NativeChoice
      label="Harness"
      options={harnessOptions.map((item) => ({ value: item.id, label: item.label }))}
      selection={harness ?? launchResolution?.selection?.harnessId}
      onSelect={changeHarness}
    />
  );

  const branchMissing = createTree && !branch.trim();
  const workspaceChoices = useMemo(
    () => workspaces?.map((item) => ({ value: item.id, label: item.title, disabled: item.disabled })) ?? [],
    [workspaces],
  );
  const shellChoices = useMemo(
    () => [
      { value: SESSION_MACHINE_TARGET, label: executionLocalLabel ?? "Local" },
      ...(executionTargets ?? []).map((item) => ({ value: item.id, label: item.label })),
    ],
    [executionLocalLabel, executionTargets],
  );
  const taskChoices = useMemo(
    () => [{ value: "", label: "None" }, ...taskOptions.map((item) => ({ value: item.id, label: item.label }))],
    [taskOptions],
  );
  const effortLevelChoices = orderedEffortLevels(catalog.effort_levels);
  const compactEffortOptions = effortOptions.map((item) => ({
    id: item.id,
    label: compactEffortLabel(item.id, item.label),
  }));
  const whoModeOptions = [
    ...(hasGroups ? [{ value: "group", label: "Group" }] : []),
    { value: "model", label: "Model" },
  ];
  const activeGroupTarget = groupLaunchTargets.find((item) => item.id === selectedLaunchTargetId)
    ?? groupLaunchTargets[0];
  const activeGroupId = activeGroupTarget?.agent ?? "";
  const activeGroupPreview = activeGroupId ? groupMembersPreview(catalog, activeGroupId) : undefined;
  const providerChoices = providerLaunchTargets.map((item) => ({
    id: item.agent,
    label: item.label,
    disabled: item.available === false,
  }));
  const hasRoutingControls =
    showHarnessRow
    || (showLaunchControls && speedOptions.length > 1)
    || (showLaunchControls && approvalOptions.length > 1)
    || (showLaunchControls && !!compactWindow && !!onCompactAtChange);

  function selectProviderById(providerId: string) {
    const providerTarget = providerLaunchTargets.find((item) => item.agent === providerId);
    if (!providerTarget) return;
    const target = smartRouting
      ? providerTarget
      : preferredAccountTarget(launchTargets, providerTarget.agent) ?? providerTarget;
    selectLaunchTarget(target);
  }

  function selectGroupById(groupId: string) {
    const groupTarget = groupLaunchTargets.find((item) => item.agent === groupId);
    if (!groupTarget) return;
    selectLaunchTarget(groupTarget);
  }

  function switchWhoMode(nextMode: WhoMode) {
    writeLaunchWhoModePref(nextMode);
    setWhoModeOverride(nextMode);
    if (nextMode === "group") {
      const target = activeGroupTarget ?? groupLaunchTargets[0];
      if (target) selectLaunchTarget(target);
      return;
    }
    const providerTarget =
      providerLaunchTargets.find((item) => item.agent === agent) ?? providerLaunchTargets[0];
    if (providerTarget) {
      const target = smartRouting
        ? providerTarget
        : preferredAccountTarget(launchTargets, providerTarget.agent) ?? providerTarget;
      selectLaunchTarget(target);
    }
  }

  function currentSingleFallbackEntry(): WhoFallbackEntry {
    if (activeWhoMode === "group" && activeGroupId) {
      return {
        id: newFallbackId(),
        kind: "group",
        groupId: activeGroupId,
        effort: effortLevel ?? "standard",
      };
    }
    return {
      id: newFallbackId(),
      kind: "model",
      providerId: agent || providerChoices[0]?.id || "claude",
      modelId: model,
      effort,
    };
  }

  function promoteToFallbackStack() {
    if (!onFallbacksChange) return;
    const first = currentSingleFallbackEntry();
    onFallbacksChange([first, suggestedNextFallback([first], catalog)]);
  }

  function handleFallbacksChange(next: WhoFallbackEntry[]) {
    if (!onFallbacksChange) return;
    if (next.length <= 1) {
      const remaining = next[0];
      if (remaining) {
        if (remaining.kind === "group") {
          switchWhoMode("group");
          selectGroupById(remaining.groupId);
          onEffortLevelChange?.(remaining.effort);
        } else {
          switchWhoMode("model");
          selectProviderById(remaining.providerId);
          changeModel(remaining.modelId);
          if (remaining.effort) changeEffort(remaining.effort);
        }
      }
      onFallbacksChange([]);
      return;
    }
    onFallbacksChange(next);
  }

  function handleAddFallback() {
    if (!onFallbacksChange) return;
    onFallbacksChange([...fallbacks, suggestedNextFallback(fallbacks, catalog)]);
  }

  const contextOptions = useMemo(
    () => [
      { value: "fresh" as const, label: "Fresh" },
      { value: "summary" as const, label: "Summary", disabled: !hasSource },
      { value: "full" as const, label: "Transcript", disabled: !hasSource },
    ],
    [hasSource],
  );
  const modeOptions = useMemo(
    () => [
      { value: "additional", label: "New" },
      { value: "replace", label: "Replace", disabled: !hasSource },
    ],
    [hasSource],
  );
  const isHandoffSheet = hasHandoff && hasSource;
  const sheetTitle = child ? "New child session" : isHandoffSheet ? "Handoff" : "New chat";
  const sheetSubtitle = !sourceSlug ? undefined : child ? `under ${sourceSlug}` : isHandoffSheet ? `from ${sourceSlug}` : undefined;
  const workspaceLabel = MOBILE_CREATE_SHEET
    ? workspaceChoices.find((option) => option.value === workspaceId)?.label
    : undefined;
  const titleMenu = MOBILE_CREATE_SHEET && onWorkspaceSelect && workspaceChoices.some(
    (option) => !option.disabled && option.value !== workspaceId,
  ) ? {
    options: workspaceChoices.filter((option) => !option.disabled || option.value === workspaceId),
    selection: workspaceId,
    onSelect: (id: string) => {
      if (id !== workspaceId) onWorkspaceSelect(id);
    },
  } : undefined;
  const showShellRow = Boolean((executionTargets && executionTargets.length > 0) || selectedExecutionTargetId);
  const worktreeToggle = (
    <NativeToggle
      label={showShellRow ? "Worktree" : "New worktree"}
      isOn={createTree}
      disabled={!canCreateTree}
      onChange={(next) => onCreateTreeChange?.(next)}
    />
  );
  // a chosen folder runs on this machine, so the browser lists its folders
  const selfMachineId = machines?.find((machine) => machine.isSelf)?.id;
  const folderRow = checkout?.folder !== undefined ? (
    <NativeActionRow
      label={checkout.folder === '~' ? 'Home' : checkout.folder.split('/').filter(Boolean).pop() || 'Choose Folder…'}
      systemImage="folder"
      onPress={() => setBrowsingFolder(true)}
    />
  ) : null;
  const folderBrowser = browsingFolder && checkout && selfMachineId ? (
    <FolderBrowser
      machineId={selfMachineId}
      initialPath={checkout.folder?.trim() || checkout.defaultTree?.path}
      onChoose={(folder) => {
        setBrowsingFolder(false);
        checkout.useFolder(folder);
      }}
      onCancel={() => setBrowsingFolder(false)}
    />
  ) : null;
  const whereRows = checkout?.defaultTree ? (
    <>
      {showShellRow ? (
        <NativeChoice
          label="Shell"
          options={shellChoices}
          selection={selectedExecutionTargetId ?? SESSION_MACHINE_TARGET}
          onSelect={(id) => onExecutionTargetChange?.(id === SESSION_MACHINE_TARGET ? undefined : id)}
          menu
        />
      ) : null}
      <NativeChoice
        label="Checkout"
        options={checkoutChoices({ checkout, canCreateTree, machines, selectedMachineId })
          .map((item) => ({ value: item.id, label: item.title, disabled: item.disabled }))}
        selection={checkoutSelection({ checkout, createTree })}
        onSelect={(id) => {
          if (id === 'folder') setBrowsingFolder(true)
          else chooseCheckout({ checkout, onCreateTreeChange }, id)
        }}
        menu
      />
      {createTree ? (
        <>
          <NativeChoice
            label="From"
            options={checkout.bases.map((ref) => ({ value: ref, label: shortRef(ref) }))}
            selection={checkout.base}
            onSelect={checkout.onBaseChange}
            menu
          />
          <NativeTextField prompt="Branch" text={branch} onChange={(next) => onBranchChange?.(next)} />
        </>
      ) : folderRow}
    </>
  ) : (
    <>
      {showShellRow ? (
        <NativePair>
          <NativeChoice
            label="Shell"
            options={shellChoices}
            selection={selectedExecutionTargetId ?? SESSION_MACHINE_TARGET}
            onSelect={(id) => onExecutionTargetChange?.(id === SESSION_MACHINE_TARGET ? undefined : id)}
            menu
          />
          {worktreeToggle}
        </NativePair>
      ) : worktreeToggle}
      {createTree ? (
        <>
          <NativeTextField prompt="Branch" text={branch} onChange={(next) => onBranchChange?.(next)} />
          <NativeTextField prompt="Path (optional)" text={path} onChange={(next) => onPathChange?.(next)} />
        </>
      ) : folderRow}
    </>
  );
  // where and who share one untitled group; only an ordered fallback list needs its own titled group.
  const nativeBody = MOBILE_CREATE_SHEET ? (
    <NativeForm
      plain
      header={orderedMachines.length ? {
        height: 48,
        content: (
          <MachinePicker
            machines={orderedMachines}
            selectedMachineId={selectedMachineId}
            auto={autoMachine}
            onMachineChange={onMachineChange}
          />
        ),
      } : undefined}
    >
      {machineNotice ? (
        <NativeSection>
          <NativeNote
            text={machineNotice.label ? `${machineNotice.label}: ${machineNotice.reason}` : machineNotice.reason}
            warning={machineNotice.status === 'warn'}
            multiline
          />
        </NativeSection>
      ) : null}
      {inFallbackMode ? <NativeSection hideRowSeparators>{whereRows}</NativeSection> : null}
      <NativeSection
        hideRowSeparators
        title={inFallbackMode ? "Try in order" : undefined}
        footer={profilesError || error || (branchMissing ? "Enter a branch name." : routeStatusMessage)}
      >
        {inFallbackMode ? (
          <>
            <LaunchFallbackStack
              catalog={catalog}
              entries={fallbacks}
              onChange={handleFallbacksChange}
              onAdd={handleAddFallback}
            />
            {profileRow}
          </>
        ) : (
          <>
            {whoModeOptions.length > 1 ? (
              <NativeChoice
                options={whoModeOptions}
                selection={activeWhoMode}
                onSelect={(value) => switchWhoMode(value as WhoMode)}
                segmented
                hideRowSeparators
              />
            ) : null}
            {activeWhoMode === "group" && hasGroups ? (
              <>
                <NativePair>
                  <NativeChoice
                    label="Size"
                    options={groupLaunchTargets.map((item) => ({
                      value: item.agent,
                      label: item.label,
                      disabled: item.available === false,
                    }))}
                    selection={activeGroupId}
                    onSelect={selectGroupById}
                    menu
                  />
                  <NativeChoice
                    label="Effort"
                    options={effortLevelChoices}
                    selection={effortLevel ?? "standard"}
                    onSelect={(id) => onEffortLevelChange?.(id)}
                    menu
                  />
                </NativePair>
                {activeGroupPreview ? <NativeNote text={activeGroupPreview} /> : null}
              </>
            ) : null}
            {activeWhoMode === "model" ? (
              <>
                <LaunchModelColumns
                  providers={providerChoices}
                  selectedProviderId={agent}
                  onSelectProvider={selectProviderById}
                  models={modelOptions}
                  selectedModelId={model}
                  onSelectModel={(id) => changeModel(id)}
                  efforts={compactEffortOptions}
                  selectedEffortId={effort}
                  onSelectEffort={(id) => changeEffort(id)}
                  accounts={selectedProviderAccountTargets.length > 0 ? accountChoices.map(({ value, label, disabled }) => ({ id: value, label, disabled })) : []}
                  selectedAccountId={accountSelection}
                  onSelectAccount={pickAccount}
                />
              </>
            ) : null}
            {whereRows}
            {profileRow}
            {hasRoutingControls ? (
              <>
                {showHarnessRow ? harnessRow : null}
                {showLaunchControls && speedOptions.length > 1 ? (
                  <NativeChoice
                    label="Speed"
                    options={speedOptions.map(({ id, label }) => ({ value: id, label }))}
                    selection={serviceTier}
                    onSelect={(speed) => {
                      if (speed !== serviceTier) confirmSessionSpeed(speed, () => onSpeedChange(speed));
                    }}
                  />
                ) : null}
                {showLaunchControls && approvalOptions.length > 1 ? (
                  <NativeChoice
                    label="Mode"
                    options={approvalOptions.map(({ id, label }) => ({ value: id, label }))}
                    selection={approval}
                    onSelect={onApprovalChange}
                    menu
                  />
                ) : null}
                {showLaunchControls && compactWindow && onCompactAtChange ? (
                  <NativeSlider
                    label="Compact at"
                    valueLabel={`${Math.round((compactAt ?? compactWindow.compact_at) / 1000)}k tokens`}
                    value={compactAt ?? compactWindow.compact_at}
                    min={COMPACT_AT_MIN_TOKENS}
                    max={Math.max(COMPACT_AT_MIN_TOKENS + COMPACT_AT_STEP_TOKENS, Math.floor(compactWindow.max_compact_at / COMPACT_AT_STEP_TOKENS) * COMPACT_AT_STEP_TOKENS)}
                    step={COMPACT_AT_STEP_TOKENS}
                    minLabel={`${COMPACT_AT_MIN_TOKENS / 1000}k`}
                    maxLabel={`${Math.floor(compactWindow.max_compact_at / COMPACT_AT_STEP_TOKENS) * COMPACT_AT_STEP_TOKENS / 1000}k`}
                    onChange={(value) => {
                      const next = Math.round(value / COMPACT_AT_STEP_TOKENS) * COMPACT_AT_STEP_TOKENS;
                      onCompactAtChange(next === compactWindow.compact_at ? undefined : next);
                    }}
                  />
                ) : null}
              </>
            ) : null}
            {onFallbacksChange ? (
              <NativeActionRow
                label="Add fallback"
                systemImage="plus"
                onPress={promoteToFallbackStack}
              />
            ) : null}
          </>
        )}
      </NativeSection>
      {hasSource ? (
        <NativeSection hideRowSeparators title="Context">
          <NativeChoice
            options={contextOptions}
            selection={launchContext}
            onSelect={(value) => onLaunchContextChange?.(value as "fresh" | ApiHandoffFidelity)}
            segmented
          />
          <NativeChoice
            label="Chat"
            options={modeOptions}
            selection={handoffMode ?? "additional"}
            onSelect={(value) => onHandoffModeChange?.(value as HandoffMode)}
            segmented
          />
        </NativeSection>
      ) : null}
      <NativeSection hideRowSeparators>
        <NativeChoice
          label="Task"
          options={taskChoices}
          selection={task ?? ""}
          onSelect={(id) => onTaskChange?.(id || undefined)}
          menu
        />
      </NativeSection>
    </NativeForm>
  ) : null;

  const submit = () => {
    if (!canCreate) return;
    if (selectedMachineId) recordSpawnMachineUse(selectedMachineId);
    onCreate(message.trim());
  };
  const whoProviders = providerLaunchTargets.map((item) => ({
    id: item.agent,
    label: item.label,
    disabled: item.available === false,
    models: modelOptionsForAgent(catalog, item.agent),
  }));
  const groupChoices = groupLaunchTargets.map((item) => ({
    value: item.agent,
    label: item.label,
    subtitle: groupMembersPreview(catalog, item.agent),
    disabled: item.available === false,
  }));
  const compactMax = compactWindow
    ? Math.max(COMPACT_AT_MIN_TOKENS + COMPACT_AT_STEP_TOKENS, Math.floor(compactWindow.max_compact_at / COMPACT_AT_STEP_TOKENS) * COMPACT_AT_STEP_TOKENS)
    : 0;
  // the message and the two decisions most chats need come first; every other
  // launch option waits behind Advanced, which stays open once opened.
  const desktopBody = MOBILE_CREATE_SHEET ? null : (
    <NativeForm>
      <DialogField>
        <textarea
          className={`${messageInput.className} tm-form-message`}
          aria-label="Message"
          placeholder="What should it work on?"
          rows={3}
          value={message}
          onChange={(event) => setMessage(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
            event.preventDefault();
            if (message.trim()) submit();
          }}
        />
      </DialogField>
      <NativeSection footer={profilesError || error || (branchMissing ? "Enter a branch name." : routeStatusMessage)}>
        <NativeChoice
          label="Project"
          options={workspaceChoices}
          selection={workspaceId}
          onSelect={(id) => onWorkspaceSelect?.(id)}
          menu
        />
        {machineNotice ? <MachineAdmissionNotice notice={machineNotice} /> : null}
        {profileRow}
        {inFallbackMode ? (
          <LaunchFallbackStack
            catalog={catalog}
            entries={fallbacks}
            onChange={handleFallbacksChange}
            onAdd={handleAddFallback}
          />
        ) : activeWhoMode === "group" && hasGroups ? (
          <NativeChoice label="Group" options={groupChoices} selection={activeGroupId} onSelect={selectGroupById} menu />
        ) : (
          <LaunchWhoPicker
            providers={whoProviders}
            provider={agent}
            model={model}
            efforts={showRecipeControls ? effortOptions : []}
            effort={effort}
            speeds={showLaunchControls ? speedOptions : []}
            speed={serviceTier}
            approvals={showLaunchControls ? approvalOptions : []}
            approval={approval}
            onApproval={onApprovalChange}
            onModel={(provider, next) => {
              setSmartRouting(true);
              onModelChange(next, provider === agent ? undefined : provider);
            }}
            onEffort={changeEffort}
            onSpeed={(speed) => {
              if (speed !== serviceTier) confirmSessionSpeed(speed, () => onSpeedChange(speed));
            }}
          />
        )}
        {activeWhoMode === "group" && activeGroupPreview && !inFallbackMode ? <NativeNote text={activeGroupPreview} /> : null}
      </NativeSection>
      <NativeDisclosure label="Advanced" isExpanded={advancedOpen} onExpandedChange={writeNewChatAdvancedPref}>
        {orderedMachines.length > 1 ? (
          <>
            <NativeChoice
              label="Machine"
              options={orderedMachines.map((item) => {
                const notice = machineLaunchNotice(item);
                return {
                  value: item.id,
                  label: item.label,
                  disabled: item.disabled,
                  subtitle: notice && <MachineAdmissionNotice notice={notice} inline />,
                };
              })}
              selection={selectedMachineId}
              onSelect={(id) => onMachineChange?.(id)}
              menu
              showDisabled
            />
            {IS_MACOS ? orderedMachines.map((item) => {
              const notice = item.id !== selectedMachineId && machineLaunchNotice(item);
              return notice ? <MachineAdmissionNotice key={item.id} notice={{ ...notice, label: item.label }} /> : null;
            }) : null}
          </>
        ) : null}
        {showShellRow ? (
          <NativeChoice
            label="Shell"
            options={shellChoices}
            selection={selectedExecutionTargetId ?? SESSION_MACHINE_TARGET}
            onSelect={(id) => onExecutionTargetChange?.(id === SESSION_MACHINE_TARGET ? undefined : id)}
            menu
          />
        ) : null}
        <NativeToggle
          label="Work on a new branch"
          isOn={createTree}
          disabled={!canCreateTree}
          onChange={(next) => onCreateTreeChange?.(next)}
        />
        {createTree ? (
          <>
            <NativeTextField prompt="Branch" text={branch} onChange={(next) => onBranchChange?.(next)} />
            <NativeTextField prompt="Folder (optional)" text={path} onChange={(next) => onPathChange?.(next)} />
          </>
        ) : null}
        {whoModeOptions.length > 1 && !inFallbackMode ? (
          <NativeChoice
            label="Run as"
            options={whoModeOptions}
            selection={activeWhoMode}
            onSelect={(value) => switchWhoMode(value as WhoMode)}
            segmented
          />
        ) : null}
        {activeWhoMode === "group" && hasGroups && !inFallbackMode ? (
          <NativeChoice
            label="Effort"
            options={effortLevelChoices}
            selection={effortLevel ?? "standard"}
            onSelect={(id) => onEffortLevelChange?.(id)}
            segmented
          />
        ) : null}
        {activeWhoMode === "model" && selectedProviderAccountTargets.length > 0 && !inFallbackMode ? (
          <NativeChoice
            label="Account"
            options={accountChoices}
            selection={accountSelection}
            onSelect={pickAccount}
            menu
          />
        ) : null}
        {showHarnessRow ? harnessRow : null}
        {showLaunchControls && compactWindow && onCompactAtChange ? (
          <NativeSlider
            label="Compact at"
            valueLabel={`${Math.round((compactAt ?? compactWindow.compact_at) / 1000)}k tokens`}
            value={compactAt ?? compactWindow.compact_at}
            min={COMPACT_AT_MIN_TOKENS}
            max={compactMax}
            step={COMPACT_AT_STEP_TOKENS}
            minLabel={`${COMPACT_AT_MIN_TOKENS / 1000}k`}
            maxLabel={`${compactMax / 1000}k`}
            onChange={(value) => {
              const next = Math.round(value / COMPACT_AT_STEP_TOKENS) * COMPACT_AT_STEP_TOKENS;
              onCompactAtChange(next === compactWindow.compact_at ? undefined : next);
            }}
          />
        ) : null}
        {hasSource ? (
          <>
            <NativeChoice
              label="Context"
              options={contextOptions}
              selection={launchContext}
              onSelect={(value) => onLaunchContextChange?.(value as "fresh" | ApiHandoffFidelity)}
              segmented
            />
            <NativeChoice
              label="Chat"
              options={modeOptions}
              selection={handoffMode ?? "additional"}
              onSelect={(value) => onHandoffModeChange?.(value as HandoffMode)}
              segmented
            />
          </>
        ) : null}
        <NativeChoice
          label="Task"
          options={taskChoices}
          selection={task ?? ""}
          onSelect={(id) => onTaskChange?.(id || undefined)}
          menu
        />
        {onFallbacksChange && !inFallbackMode ? (
          <NativeActionRow label="Add fallback" systemImage="plus" onPress={promoteToFallbackStack} />
        ) : null}
      </NativeDisclosure>
    </NativeForm>
  );

  return (
    <>
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      onClosed={onClosed}
      title={workspaceLabel ? `${isHandoffSheet ? "Handoff: " : ""}${workspaceLabel}` : sheetTitle}
      subtitle={sheetSubtitle}
      width={480}
      nativeSheet={MOBILE_CREATE_SHEET ? { titleMenu } : undefined}
      closeLabel="Cancel new session"
      secondary={{ label: "Cancel", disabled: creating, onPress: () => onOpenChange(false) }}
      primary={{
        label: creating ? creatingActionLabel : createActionLabel,
        disabled: !canCreate,
        onPress: submit,
      }}
    >
      {MOBILE_CREATE_SHEET ? nativeBody : desktopBody}
    </Dialog>
    {folderBrowser}
    </>
  );
}, sameWhileClosed)

// a closed dialog shows nothing and every effect above is gated on `open`, so
// prop churn while it stays closed must not rebuild the sheet body. the mobile
// overview re-renders on every chat switch with fresh callbacks, which made the
// two closed dialogs it mounts rebuild ~500 elements per switch.
function sameWhileClosed(prev: { open: boolean }, next: { open: boolean }) {
  if (!prev.open && !next.open) return true;
  const prevProps = prev as Record<string, unknown>;
  const nextProps = next as Record<string, unknown>;
  const keys = Object.keys(nextProps);
  return (
    keys.length === Object.keys(prevProps).length &&
    keys.every((key) => Object.is(prevProps[key], nextProps[key]))
  );
}

// the overview builds the dialog's callbacks inline, so each of its renders
// (every tick of fleet data) handed an open sheet new ones and rebuilt its whole
// body. the dialog keeps one wrapper per callback that calls the latest one, so
// an open sheet renders again only when a value it shows changes.
export function NewSessionDialog(props: ComponentProps<typeof NewSessionDialogView>) {
  const latest = useLatestRef(props);
  const callbackKeys = Object.entries(props).flatMap(([key, value]) => (typeof value === "function" ? [key] : [])).join(",");
  const callbacks = useMemo(
    () =>
      Object.fromEntries(
        callbackKeys
          .split(",")
          .filter(Boolean)
          .map((key) => [key, (...args: unknown[]) => Reflect.apply(Reflect.get(latest.current, key), undefined, args)]),
      ),
    [callbackKeys, latest],
  );
  return <NewSessionDialogView {...props} {...callbacks} />;
}
