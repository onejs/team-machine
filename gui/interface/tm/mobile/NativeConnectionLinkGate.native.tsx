import { InviteSheet } from '../access/InviteSheet'
import { joinLink } from '~/features/tm/access/member'
import { openInvite, startSharedLinks } from '~/features/tm/access/links.native'
import { useEffect, useState, type ReactNode } from "react";
import { Linking } from '~/interface/platform/linking'
import { Alert } from '~/interface/platform/alert'
import { useSafeAreaInsets, style } from "one";
import { loadConnectionProfile } from "~/features/tm/connectionProfile";
import { activatePreferredConnectionProfile } from "~/features/tm/cloud/cloudPairing";
import { hydrateTeamMachineConfig } from "~/features/tm/api";
import { clearCloudConnection } from "~/features/tm/cloud/cloudConnectionRuntime";
import { deviceKeyStore } from "~/features/tm/encryption/deviceKeyStore";
import { encryptionRandomBytes } from "~/features/tm/encryption/random";
import { useTeamMachineConnection } from "~/features/tm/store";
import { useConformanceScenario } from "~/features/tm/conformanceScenarioContext";
import { consumeInitialAlertNotification } from "~/interface/platform/alertDelivery";
import { ConnectSheet, type ConnectSheetMode } from "./ConnectSheet";
import { dismissMobileKeyboard } from "~/interface/tm/mobile/keyboardControl";
import { type NativeConnectionPrefill } from "./nativeConnectionLink";
import { openConnectionLink } from "./connectionLink";
import { column, row, singleLine, textSize } from '~/interface/layout'

const nativeConnectionLinkGateColumn = style(column, {
  pointerEvents: 'none',
  position: 'absolute',
  left: 0,
  right: 0,
  zIndex: 50,
  alignItems: 'center',
})

const connectionScopeWarning = style(row, {
  maxWidth: '80%',
  padding: 'var(--c-space-1) var(--c-space-2)',
  borderRadius: 999,
  backgroundColor: 'var(--yellow5)',
  borderWidth: 1,
  borderColor: 'var(--yellow8)',
  opacity: 0.92,
  borderStyle: 'solid',
})

const nativeConnectionLinkGateText = style(textSize[1], singleLine, { color: 'var(--yellow12)' })

export function NativeConnectionLinkGate({ children }: { children: ReactNode }) {
  const insets = useSafeAreaInsets();
  const conformanceScenario = useConformanceScenario();
  const conformanceState = conformanceScenario?.drive?.scenarioState;
  const conformanceConnectOpen =
    !!conformanceState &&
    conformanceState.startsWith("connect-") &&
    conformanceState !== "connect-connected";
  const conformanceConnectMode: ConnectSheetMode =
    conformanceState?.includes("manual") || conformanceState?.startsWith("connect-incoming-link")
      ? "manual"
      : "scan";
  const connectionState = useTeamMachineConnection();
  const connection = connectionState.connection;
  const [connectOpen, setConnectOpen] = useState(false);
  const [connectMode, setConnectMode] = useState<ConnectSheetMode>("manual");
  const [connectPrefill, setConnectPrefill] = useState<NativeConnectionPrefill>({});
  const configureConnection = connectionState.configureConnection;
  const releaseInitialLoad = connectionState.releaseInitialLoad;

  useEffect(() => {
    if (!conformanceState) return;
    if (!conformanceConnectOpen) {
      setConnectPrefill({});
      dismissMobileKeyboard();
    }
  }, [conformanceConnectOpen, conformanceState]);

  useEffect(() => {
    let cancelled = false;

    function openManualConnect(prefill: NativeConnectionPrefill) {
      setConnectPrefill(prefill);
      setConnectMode("manual");
      setConnectOpen(true);
    }

    const handleUrl = async (url: string | null) => {
      if (url && joinLink.test(url)) {
        setConnectOpen(false)
        dismissMobileKeyboard()
        void openInvite(url)
        return 'ignored'
      }
      return openConnectionLink(url, {
        configureConnection,
        closeConnect: () => setConnectOpen(false),
        dismissKeyboard: dismissMobileKeyboard,
        openManualConnect,
        isCancelled: () => cancelled,
      });
    }

    void (async () => {
      try {
        const [url] = await Promise.all([
          Linking.initialURL().catch(() => null),
          hydrateTeamMachineConfig(),
        ]);
        if (cancelled) return;
        const result = await handleUrl(url);
        if (cancelled || result !== "ignored") return;
        const profile = loadConnectionProfile();
        if (!profile) {
          clearCloudConnection();
          return;
        }
        const preferred = await activatePreferredConnectionProfile({
          profile,
          store: deviceKeyStore,
          randomBytes: encryptionRandomBytes,
          probeAttempts: 1,
          isCancelled: () => cancelled,
        });
        if (!cancelled && preferred?.transport === "daemon" && preferred.endpoint) {
          configureConnection(
            {
              baseUrl: preferred.endpoint.baseUrl,
              token: preferred.endpoint.token,
              pin: preferred.endpoint.pin,
            },
            { preserveModel: true },
          );
        }
      } catch (error) {
        if (!cancelled) {
          Alert.alert(
            "Cloud connection unavailable",
            error instanceof Error ? error.message : String(error),
          );
        }
      } finally {
        if (!cancelled) releaseInitialLoad();
      }
    })();

    const stopSharedLinks = conformanceState ? undefined : startSharedLinks()

    // Deep-link a notification tap that cold-launched the app. Running after
    // the root navigator mounts lets the overview navigation resolve on the
    // first try; the queued chat intent still survives if navigation is late.
    void consumeInitialAlertNotification();

    const sub = Linking.subscribe((url) => {
      void handleUrl(url);
    });
    return () => {
      cancelled = true;
      sub();
      stopSharedLinks?.()
    };
  }, [configureConnection, releaseInitialLoad]);

  return (
    <>
      {children}
      <InviteSheet />
      {/*
        The fleet view really is reduced here, so this has to stay visible while
        it is true. It is a small centered chip rather than a bar: it never takes
        touches, never takes a full row of any screen, and sits below sheets and
        dialogs (z 100000+) so it cannot cover what the owner opened.
      */}
      {connection.status === "live" && connection.scopeWarning ? (
        <div {...nativeConnectionLinkGateColumn} style={{ top: insets.top + 2 }}>
          <div
            {...connectionScopeWarning}
            data-testid="connection-scope-warning"
            aria-label={connection.scopeWarning}
          >
            <span {...nativeConnectionLinkGateText}>
              {connection.scopeWarning}
            </span>
          </div>
        </div>
      ) : null}
      <ConnectSheet
        open={conformanceConnectOpen || connectOpen}
        onOpenChange={(open) => {
          setConnectOpen(open);
          if (!open) setConnectPrefill({});
        }}
        initialMode={conformanceConnectOpen ? conformanceConnectMode : connectMode}
        initialUrl={
          conformanceState === "connect-manual-connecting" ||
          conformanceState === "connect-manual-server-error" ||
          conformanceState?.startsWith("connect-incoming-link")
            ? "http://127.0.0.1:7777"
            : (connectPrefill.baseUrl ?? connection.url)
        }
        initialToken={connectPrefill.token ?? connection.token}
        initialPin={connectPrefill.pin ?? connection.pin}
        status={
          conformanceState === "connect-manual-connecting" ||
          conformanceState === "connect-incoming-link-connecting"
            ? "connecting"
            : conformanceState === "connect-manual-server-error"
              ? "error"
              : connection.status
        }
        error={
          conformanceState === "connect-manual-server-error"
            ? "The deterministic Team Machine server rejected this connection."
            : connection.error
        }
        conformanceScannerState={
          conformanceState === "connect-scanner"
            ? "camera"
            : conformanceState === "connect-scanner-pairing"
              ? "pairing"
              : conformanceState === "connect-scanner-invalid"
                ? "invalid"
                : conformanceState === "connect-scanner-denied"
                  ? "denied"
                  : undefined
        }
        onConnect={(config) => {
          configureConnection(config);
          setConnectOpen(false);
        }}
      />
    </>
  );
}
