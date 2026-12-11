import { createEffect, createMemo, createSignal, For, Index, onCleanup, onMount, Show } from "solid-js";
import type { JSX } from "solid-js";
import type { AppRelease, AppSetting, AppState, AutarkUpdate, Phase, SettingSuggestion, Settings, State, TerminalStateEvent } from "./bridge";
import { api, mockMode } from "./bridge";

type PromptTheme = Settings["terminal_prompt"];
const SETTINGS_TABS = ["General", "Apps", "Preview", "Display", "Experimental", "About"] as const;
type SettingsTab = typeof SETTINGS_TABS[number];

const [upstreamVersions, setUpstreamVersions] = createSignal<Record<string, string | null>>({});
const upstreamInFlight = new Set<string>();
function compareVersions(left: string, right: string) {
  const parts = (value: string) => value.replace(/\+.*/, "").replace(/^[vV]/, "").replace(/^[^\d]*/, "").split(/[.+-]/).map(part => /^\d+$/.test(part) ? Number(part) : part.toLowerCase());
  const a = parts(left), b = parts(right);
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? 0, y = b[i] ?? 0;
    if (x === y) continue;
    if (typeof x === "number" && typeof y === "number") return x > y ? 1 : -1;
    return String(x).localeCompare(String(y));
  }
  return 0;
}
async function fetchUpstream(upstream: string): Promise<string | null> {
  if (!upstream.startsWith("npm:")) return null;
  // Only the package path is encoded; the registry expects the slash encoded.
  const pkg = upstream.slice(4).replace("/", "%2F");
  try {
    const response = await fetch(`https://registry.npmjs.org/${pkg}/latest`);
    if (!response.ok) return null;
    const version = (await response.json()).version;
    return typeof version === "string" ? version : null;
  } catch { return null; }
}
function ensureUpstream(app: AppState) {
  const npmUpstream = app.upstream?.startsWith("npm:") ? app.upstream : null;
  if (npmUpstream && !(app.id in upstreamVersions()) && !upstreamInFlight.has(app.id)) {
    upstreamInFlight.add(app.id);
    void fetchUpstream(npmUpstream).then(version => setUpstreamVersions(versions => ({ ...versions, [app.id]: version }))).finally(() => upstreamInFlight.delete(app.id));
  }
}
function resolvedUpstreamVersion(app: AppState): string | null {
  ensureUpstream(app);
  const npmUpstream = app.upstream?.startsWith("npm:") ? app.upstream : null;
  return npmUpstream ? upstreamVersions()[app.id] ?? null : app.latest_upstream;
}
function upstreamNewer(app: AppState) {
  if (!app.version_app) return false;
  const latest = resolvedUpstreamVersion(app);
  // version_check may append detail after " | "; compare the version alone.
  const installed = app.version_app.split(/\s*\|\s*/)[0];
  const upstreamVersion = latest?.split(/\s*\|\s*/)[0];
  return Boolean(upstreamVersion && compareVersions(upstreamVersion, installed) > 0);
}
import { previewLogs, previewState, previewVariants } from "./mock";
import miseLogo from "./mise.png";
import gitLogo from "./git.svg";
import pg0Logo from "./pg0.svg";

type InlineAction = "install" | "restore" | `action:${string}` | null;
const working = (p: Phase) => ["installing", "starting", "stopping", "updating", "removing"].includes(p);
const errText = (e: unknown) => {
  if (e instanceof Error) return e.message;
  if (e && typeof e === "object" && "message" in e) return String((e as { message: unknown }).message);
  return String(e);
};
const sentence = (text: string) => text ? text[0].toUpperCase() + text.slice(1) : text;
const hue = (id: string) => { let h = 0; for (const c of id) h = (h * 31 + c.charCodeAt(0)) | 0; return Math.abs(h) % 360; };
const duration = (s: number) => `${Math.floor(s / 60)}m ${String(Math.floor(s % 60)).padStart(2, "0")}s`;
const calver = (version: string | null) => version ? version.match(/^\d+\.\d+\.\d+/)?.[0] ?? version : "version unknown";
// Build metadata ("+sha") is noise in a version label; keep it in the tooltip.
const shortVersion = (version: string | null) => version?.split("+")[0] ?? null;
// Rolling window: the oldest line drops when the cap is reached, the rest stay put.
const LOG_LINES = 500;
const AUTARK_TAB = "__autark__";
// Built-in tools with a real logo; everything else falls back to its first letter.
const builtinLogo = (name: string) => {
  const lower = name.toLowerCase();
  return lower === "mise.exe" ? miseLogo : lower === "git.exe" ? gitLogo : lower === "pg0.exe" ? pg0Logo : null;
};

export default function App() {
  const [state, setState] = createSignal<State>(previewState);
  const [active, setActive] = createSignal<string | null>(previewState.settings.active_tab ?? AUTARK_TAB);
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [settingsTab, setSettingsTab] = createSignal<SettingsTab>("General");
  const [settingsReturn, setSettingsReturn] = createSignal<string | null>(null);
  const [appSettingsOpen, setAppSettingsOpen] = createSignal<string | null>(null);
  const [chooser, setChooser] = createSignal(false);
  const [chooserReturn, setChooserReturn] = createSignal<string | null>(null);
  const [search, setSearch] = createSignal("");
  const [selected, setSelected] = createSignal(0);
  const [panel, setPanel] = createSignal<InlineAction>(null);
  const [requestError, setRequestError] = createSignal("")
  const [terminalNotice, setTerminalNotice] = createSignal("")
  // The shell setting before the current default change: the open consoles still run it
  // until the user presses OK in the terminal menu.
  const [terminalSwitchFrom, setTerminalSwitchFrom] = createSignal<string | null>(null);
  // The prompt style before the current theme change, for the same open-tab offer.
  const [terminalThemeSwitchFrom, setTerminalThemeSwitchFrom] = createSignal<string | null>(null);
  // The Custom prompt editor draft; Save applies it and selects the custom theme.
  const [promptEditor, setPromptEditor] = createSignal<PromptTheme | null>(null);
  // Where the terminal menu was when Custom opened, so closing the editor returns there.
  const [promptEditorAnchor, setPromptEditorAnchor] = createSignal<{ x: number; y: number } | null>(null);
  // The shell picker hangs off the terminal button, opened with a right click.
  const [terminalMenu, setTerminalMenu] = createSignal<{ x: number; y: number } | null>(null);
  const [forceTerminalConfirm, setForceTerminalConfirm] = createSignal(false);
  // The marketplace picker hangs off the marketplace icon, opened with a right click.
  const [marketplaceMenu, setMarketplaceMenu] = createSignal<{ x: number; y: number } | null>(null);
  const [pendingChannel, setPendingChannel] = createSignal<"insider" | "dev" | null>(null);
  const closeMarketplaceMenu = () => { setMarketplaceMenu(null); setPendingChannel(null); };
  // The settings sections hang off the menu button, opened with a right click.
  const [settingsMenu, setSettingsMenu] = createSignal<{ x: number; y: number } | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [buffers, setBuffers] = createSignal<Record<string, string[]>>(mockMode() ? { "unsloth-studio": previewLogs } : {});
  const [terminalIds, setTerminalIds] = createSignal<string[]>([]);
  const [terminalSlots, setTerminalSlots] = createSignal<Record<string, HTMLElement>>({});
  const [terminalHandles, setTerminalHandles] = createSignal<Record<string, import("@xterm/xterm").Terminal>>({});
  const terminalWriters = new Map<string, { appId: string; write: (data: string) => void }>();
  // The header is static per app, so a shell restart can paint it before the new prompt.
  const terminalHeaders = new Map<string, string[]>();
  const terminalSessions = new Map<string, string>();
  const terminalExitHandlers = new Map<string, () => void>();
  const failedTerminals = new Set<string>();
  let resolveTerminalListeners!: () => void;
  let rejectTerminalListeners!: (error: unknown) => void;
  let terminalListenersState: "pending" | "ready" | "failed" = "pending";
  const terminalListenersReady = new Promise<void>((resolve, reject) => {
    resolveTerminalListeners = resolve;
    rejectTerminalListeners = reject;
  });
  void terminalListenersReady.catch(() => {});
  const ensureTerminal = (id: string, retry = false) => {
    if (!id) return;
    if (failedTerminals.has(id)) {
      if (!retry) return;
      failedTerminals.delete(id);
      setRequestError("");
    }
    setTerminalIds(ids => ids.includes(id) ? ids : [...ids, id]);
  };
  const failTerminal = (id: string) => {
    failedTerminals.add(id);
    setTerminalIds(ids => ids.filter(existing => existing !== id));
  };
  const registerTerminalSlot = (id: string, slot: HTMLElement | undefined) => {
    if (slot) {
      ensureTerminal(id);
      setTerminalSlots(slots => ({ ...slots, [id]: slot }));
    } else {
      setTerminalSlots(slots => {
        if (!slots[id]) return slots;
        const next = { ...slots };
        delete next[id];
        return next;
      });
    }
  };
  const registerTerminalSession = (appId: string, sessionId: string, write: (data: string) => void, onExit: () => void) => {
    const writer = { appId, write };
    terminalWriters.set(sessionId, writer);
    terminalSessions.set(appId, sessionId);
    terminalExitHandlers.set(sessionId, onExit);
    return () => {
      if (terminalWriters.get(sessionId) === writer) terminalWriters.delete(sessionId);
      if (terminalSessions.get(appId) === sessionId) terminalSessions.delete(appId);
      if (terminalExitHandlers.get(sessionId) === onExit) terminalExitHandlers.delete(sessionId);
    };
  };
  const setTerminalHandle = (id: string, terminal: import("@xterm/xterm").Terminal | undefined) => {
    setTerminalHandles(handles => {
      if (terminal) return { ...handles, [id]: terminal };
      if (!handles[id]) return handles;
      const next = { ...handles };
      delete next[id];
      return next;
    });
  };
  const terminalIsActive = (id: string) => {
    const app = currentApp();
    return active() === id && !settingsOpen() && !chooser() && !miseScreen() && !appSettingsOpen() && !builtinSettings()
      && (app?.id !== id || app.faq.length === 0 || appTab() === "output");
  };
  const [drafts, setDrafts] = createSignal<Record<string, Record<string, unknown>>>({});
  const [root, setRoot] = createSignal("");
  const [allConfirm, setAllConfirm] = createSignal(false);
  const [appTab, setAppTab] = createSignal<"output" | "faq">("output");
  const [sourceDrafts, setSourceDrafts] = createSignal<Record<string, string>>({});
  const [sourceRefDrafts, setSourceRefDrafts] = createSignal<Record<string, string>>({});
  const [appSettingsTab, setAppSettingsTab] = createSignal("General");
  const [localAppsConfirm, setLocalAppsConfirm] = createSignal(false);
  const [binRemoveConfirm, setBinRemoveConfirm] = createSignal<string | null>(null);
  const [pg0RemoveConfirm, setPg0RemoveConfirm] = createSignal(false);
  const [wizardStep, setWizardStep] = createSignal(1);
  const [resetConfirm, setResetConfirm] = createSignal(false);
  const [resetText, setResetText] = createSignal("");
  // A mise that lives outside Autark's bin still gets a card, otherwise Built-in looks empty.
  const builtinApps = createMemo(() => {
    const mise = state().mise;
    const entries = mise.bin.slice();
    const hasLocalMise = entries.some(entry => entry.name.toLowerCase() === "mise.exe");
    if (!hasLocalMise) entries.unshift({ name: "mise.exe", path: mise.path ?? "", version: mise.version, size: 0 });
    // git lives in Autark's mise installs, not in bin, so its card is added here.
    if (!entries.some(entry => entry.name.toLowerCase() === "git.exe")) entries.push({ name: "git.exe", path: state().git.path ?? "", version: state().git.version, size: 0 });
    // pg0 ships inside an app Python environment until it is copied into Autark bin.
    if (!entries.some(entry => entry.name.toLowerCase() === "pg0.exe")) entries.push({ name: "pg0.exe", path: state().pg0.path ?? "", version: state().pg0.version, size: 0 });
    // bin is installed by Autark and then updates itself and every tool it manages.
    if (!entries.some(entry => entry.name.toLowerCase() === "bin.exe")) entries.push({ name: "bin.exe", path: "", version: null, size: 0 });
    // A marketplace app that installs through bin already has its own card, so its
    // binary is not a built-in tool.
    const appBinaries = new Set(state().apps.filter(a => a.installed && !a.local).map(a => a.id.toLowerCase()));
    // The detail page reads state().pg0.version, so a bin copy must not report a different one.
    return entries.map(entry => entry.name.toLowerCase() === "pg0.exe" ? { ...entry, version: state().pg0.version } : entry)
      .filter(entry => !appBinaries.has(entry.name.toLowerCase().replace(/\.exe$/, "")))
      .filter(entry => `${entry.name} ${entry.version ?? ""}`.toLowerCase().includes(search().toLowerCase()));
  });
  const isResolvedMise = (name: string) => name.toLowerCase() === "mise.exe" && !state().mise.bin.some(entry => entry.name.toLowerCase() === "mise.exe");
  const [marketFilter, setMarketFilter] = createSignal<"builtin" | "marketplace" | "local">("marketplace");
  const [detailApp, setDetailApp] = createSignal<AppState | null>(null);
  const [clock, setClock] = createSignal(Date.now() / 1000);
  let dialogInput: HTMLInputElement | undefined;
  const currentApp = createMemo(() => state().apps.find(a => a.id === active()) ?? null);
  const openIds = () => state().settings.open_tabs;
  const [autarkTab, setAutarkTab] = createSignal(true);
  // Settings can reopen the mise screen instead of duplicating the picker.
  const [miseScreen, setMiseScreen] = createSignal(false);
  const [builtinTabs, setBuiltinTabs] = createSignal<string[]>([]);
  const [builtinSettings, setBuiltinSettings] = createSignal(false);
  const [builtinSettingsTab, setBuiltinSettingsTab] = createSignal("General");
  const [shortcutDone, setShortcutDone] = createSignal<string[]>([]);
  const [shortcutBusy, setShortcutBusy] = createSignal<string[]>([]);
  const available = createMemo(() => state().apps.filter(a => `${a.name} ${a.description} ${a.id}`.toLowerCase().includes(search().toLowerCase())));
  const marketplaceApps = createMemo(() => state().apps.filter(a => (marketFilter() === "local" ? a.local : !a.local) && `${a.name} ${a.description} ${a.id}`.toLowerCase().includes(search().toLowerCase())));
  const showChooser = () => { setSettingsOpen(false); setActive(null); setChooser(true); setSearch(""); setSelected(0); };
  const hideChooser = () => { setChooser(false); setAutarkTab(true); setActive(AUTARK_TAB); setSearch(""); setSelected(0); setDetailApp(null); };
  const openSettings = (tab: SettingsTab = "General") => {
    if (!settingsOpen()) {
      setSettingsReturn(active());
      setSettingsOpen(true);
      setAppSettingsOpen(null);
      setActive(null);
      setChooser(false);
    }
    setSettingsTab(tab);
  };
  const visibleConsoleId = createMemo(() => {
    const id = active();
    const app = currentApp();
    const outputVisible = !app || app.faq.length === 0 || appTab() === "output";
    return id && id !== AUTARK_TAB && outputVisible && !chooser() && !settingsOpen() && !appSettingsOpen() && !builtinSettings() && !miseScreen() ? id : null;
  });
  createEffect(() => {
    const id = visibleConsoleId();
    if (id) ensureTerminal(id, true);
  });

  onMount(() => {
    // The first console should not wait for the terminal bundle; warm it with the window.
    void Promise.all([import("@xterm/xterm"), import("@xterm/addon-fit")]).catch(() => {});
    let disposed = false;
    const cleanups: (() => void)[] = [];
    const addSubscription = async (subscription: Promise<() => void>) => {
      const cleanup = await subscription;
      if (disposed) { cleanup(); return false; }
      cleanups.push(cleanup);
      return true;
    };
    const installListeners = async () => {
      try {
        if (!await addSubscription(api.onTerminalOutput(event => {
          // While a reattaching console rebinds, output still carries the old session id.
          // One console belongs to an app, so the app's writer is the fallback.
          const writer = terminalWriters.get(event.session_id) ?? terminalWriters.get(terminalSessions.get(event.app_id) ?? "");
          if (!disposed && writer?.appId === event.app_id) writer.write(event.data);
        }))) return;
        if (!await addSubscription(api.onTerminalRequest(event => {
          // A setup used to end the shell, blacklist the app and leave this event
          // unable to remount it. Let the backend's request recover a failed console.
          if (!disposed) ensureTerminal(event.app_id, true);
        }))) return;
        if (!await addSubscription(api.onTerminalState((event: TerminalStateEvent) => {
          if (disposed || terminalSessions.get(event.app_id) !== event.session_id) return;
          if (event.state === "error") setRequestError(event.message || "Terminal operation failed.");
          if (event.state === "exited") {
            setRequestError(event.message || "Terminal session ended. Reopen this app to start a new shell.");
            terminalExitHandlers.get(event.session_id)?.();
          }
        }))) return;
        if (!await addSubscription(api.onState(s => { setState(s); setRequestError(""); }))) return;
        if (!await addSubscription(api.onFocus(id => {
          if (!id) return;
          setSettingsOpen(false); setAppSettingsOpen(null); setChooser(false); setActive(id);
        }))) return;
        if (!await addSubscription(api.onLog(({ app_id, line }) => setBuffers(prev => {
          const next = [...(prev[app_id] ?? []), line].slice(-LOG_LINES);
          // Only an environment-shaped failure gets the reinstall hint; a real app error does not.
          if (/^app exited \(exit code: [1-9]/.test(line) && /(ModuleNotFoundError|No module named|ImportError|FileNotFoundError|WinError 2\b|not recognized as an internal or external command|Access is denied|Permission denied)/i.test(next.join("\n"))) {
            next.push("Tip: a broken install can cause this. Reinstall in the app settings rebuilds it from scratch.");
          }
          return { ...prev, [app_id]: next };
        })))) return;
        terminalListenersState = "ready";
        resolveTerminalListeners();
      } catch (e) {
        terminalListenersState = "failed";
        if (!disposed) setRequestError(errText(e));
        rejectTerminalListeners(e);
        return;
      }
      if (mockMode() || disposed) return;
      try {
        const s = await api.getState();
        if (disposed) return;
        setState(s);
        setActive(s.settings.active_tab ?? AUTARK_TAB);
        for (const appId of new Set([...s.operations.map(operation => operation.app_id), ...s.apps.filter(app => app.running || working(app.phase)).map(app => app.id)])) ensureTerminal(appId);
        // New recipes should land without pressing Reload; the refresh only moves
        // the marketplace clone, running apps and their user data are untouched.
        if (s.settings.wizard_complete && s.marketplace.exists) void api.refreshMarketplace().catch(() => {});
      } catch (e) {
        if (!disposed) setRequestError(errText(e));
      }
    };
    void installListeners();
    const keys = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "t" && !e.altKey && !e.shiftKey && !(e.target instanceof HTMLElement && ["INPUT", "TEXTAREA", "SELECT"].includes(e.target.tagName))) { e.preventDefault(); setAutarkTab(true); setActive(AUTARK_TAB); setChooser(false); return; }
      if (chooser()) chooserKeys(e);
    };
    window.addEventListener("keydown", keys);
    if ("__TAURI_INTERNALS__" in window) import("@tauri-apps/api/app").then(({ getVersion }) => getVersion().then(setVersion)).catch(() => {});
    onCleanup(() => {
      disposed = true;
      for (const cleanup of cleanups.reverse()) cleanup();
      window.removeEventListener("keydown", keys);
      if (terminalListenersState === "pending") {
        terminalListenersState = "failed";
        rejectTerminalListeners(new Error("Terminal event listeners closed."));
      }
    });
  });
  const [version, setVersion] = createSignal("dev");
  const [autarkUpdate, setAutarkUpdate] = createSignal<AutarkUpdate | null>(null);
  const [autarkUpdateBusy, setAutarkUpdateBusy] = createSignal(false);
  const [autarkUpdateConfirm, setAutarkUpdateConfirm] = createSignal(false);
  const [autarkUpdateError, setAutarkUpdateError] = createSignal("");
  createEffect(() => { if (chooser()) queueMicrotask(() => dialogInput?.focus()); });
  createEffect(() => {
    const app = currentApp();
    if (!app || !working(app.phase)) return;
    setClock(Date.now() / 1000);
    const id = window.setInterval(() => setClock(Date.now() / 1000), 1000);
    onCleanup(() => window.clearInterval(id));
  });
  const logs = () => buffers()[active() ?? ""] ?? [];
  const miseLogs = () => buffers()["mise.exe"] ?? [];
  // The download script prints "mise download <n>%", so the bar follows real bytes.
  const misePercent = () => {
    const lines = miseLogs();
    for (let i = lines.length - 1; i >= 0; i--) {
      const found = lines[i].match(/(\d{1,3})%/);
      if (found) return Number(found[1]);
    }
    return null;
  };
  // The bar runs 0 to 100 only while Autark downloads its own mise.
  const [miseInstalling, setMiseInstalling] = createSignal(false);
  const downloading = () => miseInstalling() && busy();
  const loadingPercent = () => (miseInstalling() ? (misePercent() ?? 0) : pickPercent());
  createEffect(() => { if (!busy()) { setMiseInstalling(false); setResetting(false); } });
  createEffect(() => document.body.classList.toggle("is-loading", miseInstalling() || misePicking() || resetting()));
  const localInstalled = () => state().mise.bin.some(entry => entry.name.toLowerCase() === "mise.exe");
  const builtinInstalled = (id: string | null) => {
    const name = id?.toLowerCase();
    if (!name) return false;
    if (name === "git.exe") return state().git.installed;
    if (name === "pg0.exe") return state().pg0.available && !!state().pg0.path?.startsWith(state().settings.root);
    return state().mise.bin.some(entry => entry.name.toLowerCase() === name);
  };
  const binAvailable = () => state().mise.bin.some(entry => entry.name.toLowerCase() === "bin.exe");
  const binEntry = (name: string) => state().mise.bin.find(entry => entry.name.toLowerCase() === name.toLowerCase());
  const builtinVersion = (id: string | null) => {
    const name = id?.toLowerCase();
    if (!name) return null;
    if (name === "git.exe") return state().git.version;
    if (name === "pg0.exe") return state().pg0.version;
    if (name === "mise.exe") return state().mise.version;
    return binEntry(name)?.version ?? null;
  };
  const builtinOwnership = (id: string | null) => {
    const name = id?.toLowerCase();
    if (!name) return "Not installed";
    if (name === "git.exe") return state().git.installed ? "By Autark" : state().git.external?.from_mise ? "By mise" : state().git.external ? "By your machine" : "Not installed";
    if (name === "pg0.exe") return state().pg0.available ? "By Autark" : "Not installed";
    if (name === "mise.exe") return state().mise.source === "local" ? "By Autark" : "By your machine";
    if (name === "bin.exe") return binAvailable() ? "By Autark" : "Not installed";
    return binAvailable() ? "By bin" : "Not installed";
  };
  const localSelected = () => {
    const selected = state().mise.path;
    return !!selected && selected.toLowerCase() === state().mise.local_path.toLowerCase();
  };
  // Picking a working mise moves on, so the step is not a dead end.
  const [misePicking, setMisePicking] = createSignal(false);
  const [misePickTarget, setMisePickTarget] = createSignal<string | null>(null);
  const [resetting, setResetting] = createSignal(false);
  const [pickPercent, setPickPercent] = createSignal(0);
  createEffect(() => {
    if (!misePicking() && !resetting()) return;
    setPickPercent(0);
    const timer = setInterval(() => setPickPercent(value => (value >= 90 ? 90 : value + 6)), 40);
    onCleanup(() => clearInterval(timer));
  });
  const pickMise = async (path: string) => {
    setMisePicking(true);
    setMisePickTarget(path);
    try {
      const next = await api.setMisePath(path);
      if (next.mise.available && !next.settings.wizard_complete) setWizardStep(4);
      return next;
    } finally {
      setMisePicking(false);
      setMiseScreen(false);
    }
  };
  const logEntriesFor = (lines: string[]) => lines.flatMap((line, index) => {
      const notice = lineTone(line) === "tone-error" || lineTone(line) === "tone-warning" || /\btip\b/i.test(line);
      const previous = lines[index - 1] ?? "";
      const previousNotice = lineTone(previous) === "tone-error" || lineTone(previous) === "tone-warning" || /\btip\b/i.test(previous);
      const spacer = index > 0 && (/^\$ /.test(line) || (notice && !previousNotice));
      return [...(spacer ? [{ id: `${index}-spacer`, line: "", spacer: true }] : []), { id: `${index}-line`, line, spacer: false }];
    });
  const run = async (fn: () => Promise<State | void>, updateActive = true) => {
    setBusy(true); setRequestError("");
    try {
      if (!mockMode()) await terminalListenersReady;
      const next = await fn();
      if (next) { const current = active(); setState(next); if (updateActive && !isBuiltin(current) && current !== AUTARK_TAB) setActive(next.settings.active_tab ?? (current === null ? null : AUTARK_TAB)); }
      return true;
    }
    catch (e) { setRequestError(errText(e)); return false; }
    finally { setBusy(false); }
  };
  const selectTab = (id: string | null) => {
    if (id === AUTARK_TAB) { setActive(AUTARK_TAB); setChooser(false); }
    else { setActive(id); setChooser(false); }
    setSettingsOpen(false);
    if (!mockMode()) persistActiveTab();
  };
  const openApp = (id: string) => {
    if (openIds().includes(id)) {
      selectTab(id);
      setChooser(false);
      return;
    }
    // Focus the new tab before the request, otherwise the reply puts the new-tab view back.
    setActive(id);
    if (mockMode()) { setState(s => ({ ...s, settings: { ...s.settings, open_tabs: [...s.settings.open_tabs, id], active_tab: id } })); }
    else void run(() => api.openAppTab(id));
    setAutarkTab(false);
    setChooser(false);
  };
  const visibleTabs = () => [...openIds(), ...builtinTabs(), ...(autarkTab() ? [AUTARK_TAB] : [])];
  // Browsers activate the tab that takes the closed one's place, then the one before it.
  const neighborAfterClose = (id: string) => {
    const list = visibleTabs(), rest = list.filter(tab => tab !== id);
    return list[list.indexOf(id) + 1] ?? rest[rest.length - 1] ?? AUTARK_TAB;
  };
  const activate = (id: string) => {
    setActive(id);
    setChooser(false);
    if (id === AUTARK_TAB) setAutarkTab(true);
  };
  const persistTab = (chosen: string) => chosen !== AUTARK_TAB && !isBuiltin(chosen) ? chosen : null;
  const persistedActive = () => {
    const id = active();
    return id && id !== AUTARK_TAB && !isBuiltin(id) ? id : null;
  };
  let activeTabWrite = Promise.resolve();
  const persistActiveTab = () => {
    if (mockMode()) return;
    const id = persistedActive();
    activeTabWrite = activeTabWrite.then(() => api.setActiveTab(id)).then(() => {
      if (persistedActive() !== id) persistActiveTab();
    }).catch(() => undefined);
  };
  const closeTab = (id: string, event: MouseEvent) => {
    event.stopPropagation();
    const wasActive = active() === id;
    const chosen = wasActive ? neighborAfterClose(id) : active();
    // Activate before removing, so the empty-window guard never sees a gap.
    if (wasActive && chosen) activate(chosen);
    if (mockMode()) {
      setState(s => ({ ...s, settings: { ...s.settings, open_tabs: openIds().filter(x => x !== id), active_tab: chosen && persistTab(chosen) } }));
      return;
    }
    void run(async () => {
      const closed = await api.closeTab(id);
      if (wasActive && active() === chosen) persistActiveTab();
      return closed;
    }, false);
  };
  const builtinName = (id: string | null) => (id ?? "").replace(/\.exe$/i, "");
  const isBuiltin = (id: string | null) => builtinTabs().includes(id ?? "");
  // Leaving the tool closes its settings page, so it never reopens by itself.
  createEffect(() => { active(); setBuiltinSettings(false); });  const openBuiltin = (name: string) => {
    if (!builtinTabs().includes(name)) setBuiltinTabs(tabs => [...tabs, name]);
    setActive(name); setAutarkTab(false); setChooser(false); setSettingsOpen(false); setAppSettingsOpen(null); setBuiltinSettings(false);
  };
  const closeBuiltin = (name: string, event: MouseEvent) => {
    event.stopPropagation();
    const wasActive = active() === name;
    const chosen = wasActive ? neighborAfterClose(name) : active();
    // Activate before removing, so the empty-window guard never sees a gap.
    if (wasActive && chosen) activate(chosen);
    setBuiltinTabs(tabs => tabs.filter(x => x !== name));
    if (!wasActive || !chosen) return;
    if (mockMode()) {
      setState(s => ({ ...s, settings: { ...s.settings, active_tab: persistTab(chosen) } }));
      return;
    }
    persistActiveTab();
  };
  const closeAutarkTab = (event: MouseEvent) => {
    event.stopPropagation();
    const wasActive = active() === AUTARK_TAB;
    const chosen = wasActive ? neighborAfterClose(AUTARK_TAB) : active();
    if (!wasActive) { setAutarkTab(false); return; }
    if (!chosen || chosen === AUTARK_TAB) { setAutarkTab(true); setActive(AUTARK_TAB); return; }
    activate(chosen);
    setAutarkTab(false);
    if (mockMode()) {
      setState(s => ({ ...s, settings: { ...s.settings, active_tab: persistTab(chosen) } }));
      return;
    }
    persistActiveTab();
  };
  // Never leave the window empty: a closed or unknown tab opens the Autark tab again.
  createEffect(() => {
    if (!state().settings.wizard_complete || !state().mise.available || miseScreen() || settingsOpen() || chooser()) return;
    const id = active();
    if (id === AUTARK_TAB || isBuiltin(id) || currentApp()) return;
    setAutarkTab(true);
    setActive(AUTARK_TAB);
  });
  const action = (kind: "install" | "update" | "reinstall" | "start" | "stop" | "open" | "remove" | "cancel", app: AppState) => {
    if (mockMode()) {
      if (kind === "install" || kind === "update" || kind === "reinstall") setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, ...previewVariants.installing } : a) }));
      else if (kind === "start") setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, phase: "running", url: "http://127.0.0.1:8888" } : a) }));
      else if (kind === "stop") setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, phase: "installed", url: null } : a) }));
      else if (kind === "remove") setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, installed: false, phase: "not_installed", version_installed: null, version_app: null, preview: null, restore_available: false } : a) }));
      return;
    }
    const id = app.id;
    void run(() => kind === "install" ? api.installApp(id, true) : kind === "update" ? api.updateApp(id, true) : kind === "reinstall" ? api.reinstallApp(id, true) : kind === "start" ? api.startApp(id) : kind === "stop" ? api.stopApp(id) : kind === "open" ? api.openApp(id) : kind === "remove" ? api.removeApp(id, "REMOVE") : api.cancelOperation(id));
  };
  const appBusy = (a: AppState) => working(a.phase) || state().operations.some(op => op.app_id === a.id);
  // Tabs show yellow while installing or updating, green for other running commands, red after a failure.
  const tabDot = (a: AppState | undefined) => {
    if (!a) return "";
    const ops = state().operations.filter(op => op.app_id === a.id).map(op => op.kind);
    if (["installing", "updating", "removing"].includes(a.phase) || ops.some(kind => ["install", "update", "reinstall", "remove"].includes(kind))) return "busy";
    if (appBusy(a)) return "live";
    return a.phase === "failed" ? "failed" : "";
  };
  const changeRoot = async () => {
    try {
      const parent = mockMode() ? "D:\\Portable" : await api.pickDirectory("root_parent");
      if (!parent) return;
      const folder = state().settings.folder_name.trim() || "Autark";
      const settings = { ...state().settings, root: `${parent.replace(/[\\/]+$/, "")}\\${folder}` };
      if (mockMode()) setState(s => ({ ...s, settings }));
      else await run(() => api.saveSettings(settings));
    } catch (e) { setRequestError(errText(e)); }
  };
  const chooseRoot = async () => {
    try {
      const picked = mockMode() ? "D:\\Portable" : await api.pickDirectory("root_parent");
      if (!picked) return;
      const settings = { ...state().settings, root: picked };
      if (mockMode()) setState(s => ({ ...s, settings }));
      else await run(() => api.saveSettings({ ...state().settings, root: picked }, false));
    } catch (e) { setRequestError(errText(e)); }
  };
  createEffect(() => {
    if (!terminalMenu()) return;
    // Clicks inside the menu must not close it: the switch warning needs a real confirmation.
    const close = (event: MouseEvent) => {
      if ((event.target as HTMLElement | null)?.closest(".terminal-menu")) return;
      setTerminalMenu(null); setForceTerminalConfirm(false);
    };
    const escape = (e: KeyboardEvent) => { if (e.key === "Escape") setTerminalMenu(null); };
    const timer = setTimeout(() => window.addEventListener("mousedown", close), 0);
    window.addEventListener("keydown", escape);
    onCleanup(() => { clearTimeout(timer); window.removeEventListener("mousedown", close); window.removeEventListener("keydown", escape); });
  });
  createEffect(() => {
    if (!marketplaceMenu()) return;
    // A click inside keeps the menu open so an Insider or Dev switch can be confirmed here.
    const close = (event: MouseEvent) => {
      if ((event.target as HTMLElement | null)?.closest(".marketplace-menu")) return;
      closeMarketplaceMenu();
    };
    const escape = (e: KeyboardEvent) => { if (e.key === "Escape") closeMarketplaceMenu(); };
    const timer = setTimeout(() => window.addEventListener("mousedown", close), 0);
    window.addEventListener("keydown", escape);
    onCleanup(() => { clearTimeout(timer); window.removeEventListener("mousedown", close); window.removeEventListener("keydown", escape); });
  });
  createEffect(() => {
    if (!settingsMenu()) return;
    const close = (event: MouseEvent) => {
      if ((event.target as HTMLElement | null)?.closest(".settings-menu")) return;
      setSettingsMenu(null);
    };
    const escape = (e: KeyboardEvent) => { if (e.key === "Escape") setSettingsMenu(null); };
    const timer = setTimeout(() => window.addEventListener("mousedown", close), 0);
    window.addEventListener("keydown", escape);
    onCleanup(() => { clearTimeout(timer); window.removeEventListener("mousedown", close); window.removeEventListener("keydown", escape); });
  });
  // Open consoles keep the shell they started with. Only an explicit choice replaces
  // them, and only while they are idle; a running job is left alone.
  const applyTerminalSwitchToTabs = async (label: string) => {
    if (mockMode()) { setTerminalNotice("Preview terminals keep their shell."); return; }
    const handles = terminalHandles();
    let updated = 0;
    let failed = false;
    for (const [appId, sessionId] of [...terminalSessions.entries()]) {
      const term = handles[appId];
      if (!term) continue;
      try {
        const previous = terminalHeaders.get(appId);
        term.reset();
        if (previous) term.write(previous.join("\r\n") + "\r\n");
        const header = await api.restartAppTerminal(sessionId, term.cols, term.rows);
        terminalHeaders.set(appId, header);
        if (!previous) term.write(header.join("\r\n") + "\r\n");
        updated += 1;
      } catch (error) {
        failed = true;
        setRequestError(errText(error));
      }
    }
    if (updated > 0) setTerminalNotice(`${updated} terminal switched to ${label}.`);
    // Keep the warning when a running job refused the switch so it can be retried.
    if (!failed) { setTerminalSwitchFrom(null); setTerminalThemeSwitchFrom(null); }
  };
  const applyTerminalTypeToTabs = () => applyTerminalSwitchToTabs("the new default shell");
  const applyTerminalThemeToTabs = () => applyTerminalSwitchToTabs("the new prompt style");
  const setTerminalTheme = (terminal_theme: string) => {
    const previous = state().settings.terminal_theme;
    const settings = { ...state().settings, terminal_theme };
    if (mockMode()) { setState(s => ({ ...s, settings })); return; }
    void run(async () => {
      const next = await api.saveSettings(settings);
      const pending = terminalThemeSwitchFrom();
      if (terminal_theme === pending) setTerminalThemeSwitchFrom(null);
      else if (!pending && terminal_theme !== previous && terminalSessions.size > 0) setTerminalThemeSwitchFrom(previous);
      return next;
    });
  };
  const openPromptEditor = () => {
    setPromptEditorAnchor(terminalMenu());
    setTerminalMenu(null);
    setPromptEditor({ ...state().settings.terminal_prompt });
  };
  const closePromptEditor = () => {
    setPromptEditor(null);
    const anchor = promptEditorAnchor();
    setPromptEditorAnchor(null);
    if (anchor) setTerminalMenu(anchor);
  };
  const updatePromptDraft = (patch: Partial<PromptTheme>) =>
    setPromptEditor(draft => draft ? { ...draft, ...patch } : draft);
  const savePromptTheme = (draft: PromptTheme) => {
    const previous = state().settings.terminal_theme;
    const settings = { ...state().settings, terminal_theme: "custom", terminal_prompt: draft };
    closePromptEditor();
    if (mockMode()) {
      setState(s => ({ ...s, settings }));
      if (terminalSessions.size > 0) {
        setTerminalThemeSwitchFrom(previous);
        setTerminalNotice("Custom prompt saved. Open the terminal menu to update open tabs.");
      }
      return;
    }
    void run(async () => {
      const next = await api.saveSettings(settings);
      if (terminalSessions.size > 0) {
        setTerminalThemeSwitchFrom(previous);
        setTerminalNotice("Custom prompt saved. Open the terminal menu to update open tabs.");
      }
      return next;
    });
  };
  const setTerminal = (terminal: string) => {
    const previous = state().settings.terminal;
    const settings = { ...state().settings, terminal };
    if (mockMode()) { setState(s => ({ ...s, settings })); return; }
    void run(async () => {
      const next = await api.saveSettings(settings);
      const pending = terminalSwitchFrom();
      if (terminal === pending) setTerminalSwitchFrom(null);
      else if (!pending && terminal !== previous && terminalSessions.size > 0) setTerminalSwitchFrom(previous);
      return next;
    });
  };
  const checkAutarkUpdate = async () => {
    setAutarkUpdateBusy(true);
    setAutarkUpdateError("");
    setAutarkUpdateConfirm(false);
    try {
      if (mockMode()) {
        setAutarkUpdate({ current: version(), latest: "2026.12.1", available: true, supported: true });
      } else {
        setAutarkUpdate(await api.checkAutarkUpdate());
      }
    } catch (error) {
      setAutarkUpdateError(errText(error));
    } finally {
      setAutarkUpdateBusy(false);
    }
  };
  const installAutarkUpdate = async () => {
    setAutarkUpdateConfirm(false);
    setAutarkUpdateError("");
    if (mockMode()) {
      setAutarkUpdateError("Self-update requires the Windows launcher.");
      return;
    }
    setAutarkUpdateBusy(true);
    try {
      await api.installAutarkUpdate();
    } catch (error) {
      setAutarkUpdateError(errText(error));
      setAutarkUpdateBusy(false);
    }
  };
  const autarkUpdateText = () => {
    const update = autarkUpdate();
    if (!update) return "Check GitHub for the latest release.";
    if (!update.supported) return "Self-update is available in release builds only.";
    return update.available
      ? `Version v${update.latest} is available. You are running v${update.current}.`
      : `You are running the latest release (v${update.latest}).`;
  };
  const migratePg0 = (app: AppState, toShared: boolean) => void run(async () => {
    const target = toShared ? "Autark's shared folder" : `${app.name}'s own folder`;
    if (!window.confirm(`Copy the pg0 PostgreSQL binaries into ${target}? The current copy is backed up and stays in place.`)) return;
    if (mockMode()) return;
    return api.migratePg0(app.id, toShared);
  });  const setForceTerminal = (force_terminal_operations: boolean) => {
    const settings = { ...state().settings, force_terminal_operations };
    if (mockMode()) { setState(s => ({ ...s, settings })); return; }
    void run(() => api.saveSettings(settings));
  };  const setGlobalPref = (key: "tray_enabled" | "start_with_windows" | "close_to_tray" | "experimental_local_apps" | "force_local_mise" | "animations" | "developer_mode" | "collapse_actions", next: boolean) => {
    const settings = { ...state().settings, [key]: next };
    if (key === "experimental_local_apps" && !next) setMarketFilter("marketplace");
    if (mockMode()) setState(s => ({ ...s, settings }));
    else void run(() => api.saveSettings(settings, false));
  };
  const enableLocalApps = () => {
    setLocalAppsConfirm(false);
    const settings = { ...state().settings, experimental_local_apps: true };
    if (mockMode()) setState(s => ({ ...s, settings }));
    else void run(() => api.saveSettings(settings, false));
  };
  const addLocalApp = () => void run(async () => {
    const path = mockMode() ? "D:\\Manifests\\my-local-app\\app.json" : await api.pickFile("Choose an app manifest");
    if (!path) return;
    if (mockMode()) {
      const app = { ...previewState.apps[3], id: `local-app-${state().apps.length}`, name: "Local app" };
      setState(s => ({ ...s, apps: [...s.apps, app] }));
      return;
    }
    return api.addLocalApp(path);
  });
  const replaceLocalApp = (app: AppState) => void run(async () => {
    const path = mockMode() ? "D:\\Manifests\\replacement\\app.json" : await api.pickFile("Choose a replacement app manifest");
    if (!path) return;
    if (mockMode()) {
      setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, name: "Replaced local app" } : a) }));
      return;
    }
    return api.replaceLocalApp(app.id, path);
  });
  const setAppPref = (app: AppState, key: keyof AppState["prefs"], next: boolean) => {
    const prefs = { ...app.prefs, [key]: next };
    if (mockMode()) setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, prefs } : a) }));
    else void run(() => api.saveAppPrefs(app.id, prefs));
  };
  const sourceRefValue = (app: AppState) => sourceRefDrafts()[app.id] ?? app.prefs.source_ref ?? "";
  const clearSourceRefDraft = (id: string, submitted: string) => setSourceRefDrafts(d => {
    if (d[id] !== submitted) return d;
    const next = { ...d };
    delete next[id];
    return next;
  });
  const saveSourceRef = async (app: AppState, value: string | null) => {
    const source_ref = value?.trim() || null;
    const submitted = source_ref ?? "";
    setSourceRefDrafts(d => ({ ...d, [app.id]: submitted }));
    const prefs = { ...app.prefs, source_ref };
    if (mockMode()) {
      const effectiveRef = source_ref ?? (app.source_releases ? null : app.source_branch);
      setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, prefs, source_ref: effectiveRef, source_reinstall_required: a.installed && effectiveRef !== null && effectiveRef !== a.installed_source_ref } : a) }));
      clearSourceRefDraft(app.id, submitted);
      return;
    }
    if (await run(() => api.saveAppPrefs(app.id, prefs))) clearSourceRefDraft(app.id, submitted);
  };
  const saveDraft = (app: AppState) => {
    const settings = Object.fromEntries(Object.entries(drafts()[app.id] ?? app.settings).filter(([key]) => !app.settings_locked.some(lock => lock.key === key)));
    if (mockMode()) setState(s => ({ ...s, apps: s.apps.map(a => a.id === app.id ? { ...a, settings } : a) }));
    else void run(() => api.saveAppSettings(app.id, settings));
    setDrafts(d => { const next = { ...d }; delete next[app.id]; return next; });
  };
  const draftValue = (app: AppState, key: string) => (drafts()[app.id] ?? app.settings)[key];
  const setDraftValue = (app: AppState, key: string, value: unknown) => setDrafts(d => ({ ...d, [app.id]: { ...(d[app.id] ?? app.settings), [key]: value } }));
  const dirty = (app: AppState) => {
    const editable = (settings: Record<string, unknown>) => Object.fromEntries(Object.entries(settings).filter(([key]) => !app.settings_locked.some(lock => lock.key === key)));
    return JSON.stringify(editable(drafts()[app.id] ?? app.settings)) !== JSON.stringify(editable(app.settings));
  };
  const chooseFolder = async (app: AppState, field: AppSetting) => {
    try {
      const dir = mockMode() ? `D:\\Portable\\Autark\\apps\\${app.id}\\${field.kind === "file" ? "llm-api-key.txt" : "huggingface"}` : field.kind === "file" ? await api.pickFile(`Choose ${field.label}`, "any") : await api.pickDirectory("root_parent");
      if (dir) setDraftValue(app, field.key, asPortable(dir, `${state().settings.root}\\apps\\${app.id}`));
    }
    catch (e) { setRequestError(errText(e)); }
  };
  // A click must say something happened; the shell itself opens in its own window.
  const openTerminal = () => {
    if (mockMode()) { setTerminalNotice("Terminal opened in the preview folder."); return; }
    void api.openTerminal().then(message => setTerminalNotice(message)).catch(e => setRequestError(errText(e)));
  };
  createEffect(() => {
    if (!terminalNotice()) return;
    const timer = setTimeout(() => setTerminalNotice(""), 6000);
    onCleanup(() => clearTimeout(timer));
  });
  const openUrl = (url: string) => { if (!mockMode()) void api.openUrl(url).catch(e => setRequestError(errText(e))); };
  const revealFile = (path: string) => { if (!mockMode()) void api.revealFile(path).catch(e => setRequestError(errText(e))); };
  const reveal = (target: "root" | "marketplace" | "app" | "settings", id?: string) => { if (!mockMode()) void api.revealPath(target, id).catch(e => setRequestError(errText(e))); };
  const refresh = () => mockMode() ? undefined : void run(() => api.refreshMarketplace());
  const marketplaceChannel = () => state().settings.marketplace_channel || "stable";
  const channelLabel = () => {
    const channel = marketplaceChannel();
    return channel === "stable" ? "Stable" : channel === "insider" ? "Insider" : channel === "dev" ? "Dev" : channel;
  };
  const CHANNEL_VALUES = ["", "insider", "dev"];
  const customChannel = () => {
    const channel = state().settings.marketplace_channel;
    return CHANNEL_VALUES.includes(channel) ? "" : channel;
  };
  const pickBranch = () => {
    const branch = window.prompt("Marketplace branch to follow", customChannel() || "dev");
    if (branch === null) return;
    const value = branch.trim();
    if (!value) return;
    setChannel(value);
  };
  const setChannel = (channel: string, confirmed = false): boolean => {
    const target = channel === "stable" ? "" : channel;
    if (target === (state().settings.marketplace_channel || "")) {
      setPendingChannel(null);
      return true;
    }
    // A preview catalogue can carry unpublished recipes; developer mode skips the warning.
    // The warning is rendered inside the marketplace menu, not in a browser dialog.
    if (!confirmed && target && !state().settings.marketplace_channel && !state().settings.developer_mode) {
      setPendingChannel(target === "insider" || target === "dev" ? target : null);
      return false;
    }
    setPendingChannel(null);
    if (mockMode()) {
      setState(s => ({ ...s, settings: { ...s.settings, marketplace_channel: target }, marketplace: { ...s.marketplace, source: target } }));
      return true;
    }
    void run(() => api.setMarketplaceChannel(target, true));
    return true;
  };
  const doUpdateAll = () => {
    if (mockMode()) return;
    setAllConfirm(false); void run(() => api.updateAll(true));
  };
  const sourceValue = (a: AppState) => sourceDrafts()[a.id] ?? a.preview ?? "";
  const setSourceValue = (a: AppState, value: string) => setSourceDrafts(d => ({ ...d, [a.id]: value }));
  const clearSourceDraft = (id: string, submitted: string) => setSourceDrafts(d => {
    // Keep text the user typed while the refresh was running.
    if ((d[id] ?? "").trim() !== submitted) return d;
    const next = { ...d };
    delete next[id];
    return next;
  });
  const applyAppSource = async (a: AppState) => {
    const source = sourceValue(a).trim();
    setSourceValue(a, source);
    if (mockMode()) {
      setState(s => ({ ...s, apps: s.apps.map(x => x.id === a.id ? { ...x, preview: source || null, restore_available: !!source } : x) }));
      clearSourceDraft(a.id, source);
      return;
    }
    await run(() => api.refreshAppSource(a.id, source));
    // Let the input follow the stored source instead of keeping the entered text.
    clearSourceDraft(a.id, source);
  };
  const reloadAppSource = (a: AppState) => { if (!mockMode()) void run(() => api.refreshAppSource(a.id)); };
  // Manifest groups become tabs; preview is a reserved id, so a group named
  // "Preview" keeps its own tab and its settings stay editable.
  const PREVIEW_TAB = "__preview";
  const tabLabel = (tab: string) => tab === PREVIEW_TAB ? "Preview" : tab;
  const appTabs = (a: AppState) => ["General", ...new Set(a.settings_schema.map(f => f.group).filter((g): g is string => Boolean(g) && g !== "General")), ...(a.local || !a.installed ? [] : [PREVIEW_TAB])];
  const tabFields = (a: AppState, tab: string) => a.settings_schema.filter(f => (f.group ?? "General") === tab);
  const currentTab = (a: AppState) => appTabs(a).includes(appSettingsTab()) ? appSettingsTab() : "General";
  const restoreApp = (a: AppState) => {
    if (mockMode()) {
      setState(s => ({ ...s, apps: s.apps.map(x => x.id === a.id ? { ...x, preview: null, restore_available: false } : x) }));
      return;
    }
    void run(() => api.restoreApp(a.id, true));
  };
  const windowAction = async (what: "minimize" | "maximize" | "close") => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const w = getCurrentWindow();
    if (what === "minimize") await w.minimize(); else if (what === "maximize") await w.toggleMaximize(); else await w.close();
  };
  const chooserKeys = (e: KeyboardEvent) => {
    if (e.key === "Escape" && detailApp()) { setDetailApp(null); return; }
    if (detailApp()) return;
    if (e.key === "Escape") { hideChooser(); setMiseScreen(false); }
    if (e.key === "ArrowDown") { e.preventDefault(); setSelected(i => Math.min(i + 1, available().length - 1)); }
    if (e.key === "ArrowUp") { e.preventDefault(); setSelected(i => Math.max(i - 1, 0)); }
    if (e.key === "Enter" && available()[selected()]) activateMarketplaceApp(available()[selected()]);
  };
  const activateMarketplaceApp = (a: AppState) => {
    if (a.installed) openApp(a.id);
    else installMarketplaceApp(a);
  };
  const installMarketplaceApp = (a: AppState) => {
    if (busy() || working(a.phase)) return;
    setChooser(false); setSettingsOpen(false);
    if (mockMode()) { openApp(a.id); action(a.installed ? "update" : "install", a); return; }
    void run(async () => {
      const wasOpen = openIds().includes(a.id);
      const opened = wasOpen ? await api.setActiveTab(a.id) : await api.openAppTab(a.id);
      if (!wasOpen) setAutarkTab(false);
      setState(opened); setActive(a.id);
      return a.installed ? api.updateApp(a.id, true) : api.installApp(a.id, true);
    });
  };
  const updateSettingsSchema = (a: AppState) => {
    if (!a.settings_update_available || !a.installed || a.local || a.preview || a.running || working(a.phase) || state().busy || dirty(a)) return;
    if (!confirm(`Update ${a.name}'s settings schema? A backup will be created. Existing values are preserved where possible; removed settings may be migrated. This does not reinstall or update the app.`)) return;
    if (mockMode()) {
      setState(s => ({ ...s, apps: s.apps.map(x => x.id === a.id ? { ...x, settings_update_available: false } : x) }));
      return;
    }
    void run(() => api.updateAppSettings(a.id, true));
  };

  // Setup is required until mise, bin and git are all available. A finished
  // wizard still reopens at the first tool that went missing.
  const setupStep = () => {
    if (!state().settings.wizard_complete) return wizardStep();
    if (!state().mise.available) return 3;
    if (!state().bin.available) return 4;
    if (!state().git.installed && !state().git.external) return 5;
    return 0;
  };
  const setupRequired = () => setupStep() !== 0;
  // One pane at a time: intro, then folder, then mise, then bin. A reopened mise screen wins.
  const pane = () => miseScreen() ? misePane() : setupStep() === 1 ? introPane() : setupStep() === 2 ? folderPane() : setupStep() === 3 ? misePane() : setupStep() === 4 ? binPane() : gitPane();
  const introPane = () => (
    <>
      <div class="empty-mark" aria-hidden="true">autark</div>
      <h1>Apps installed properly on Windows</h1>
      <div class="intro-copy">
        <p>Autark is free, has no ads and collects no diagnostics or telemetry. Nothing leaves your machine unless you ask for it. The source is public under AGPL-3.0: <button class="inline-link" onClick={() => openUrl("https://github.com/verzly/autark")}>github.com/verzly/autark</button>.</p>
        <p>Built by <button class="inline-link" onClick={() => openUrl("https://github.com/rozsazoltan")}>rozsazoltan</button>.</p>
        <p>Apps with heavy setup steps are usually only practical with Docker on Windows. Autark installs them natively instead, so their dependencies never collide and nothing is scattered across random places on the machine.</p>
        <p>Every app lives in one folder, with its data and dependencies kept in order. Install, update, remove or run an app with one click, plus any extra command the app declares.</p>
        <p>Apps come from the marketplace. They are third-party and their install steps are checked before a recipe is published. Have an app idea or found a bug? Report it in <button class="inline-link" onClick={() => openUrl("https://github.com/verzly/autark/issues")}>autark issues</button> or in the <button class="inline-link" onClick={() => openUrl("https://github.com/verzly/autark-marketplace")}>marketplace</button>.</p>
      </div>
      <button class="button primary" onClick={() => setWizardStep(2)}>Next</button>
    </>
  );
  const folderPane = () => (
    <>
      <div class="empty-mark" aria-hidden="true">autark</div>
      <h1>Where should Autark keep its files?</h1>
          <p class="settings-muted">Settings, the marketplace clone, runtime tools and every app live in this folder.</p>
          <button class="path path-edit" title="Change Autark folder" onClick={() => void chooseRoot()}><span>{state().settings.root}</span><span class="icon-button"><Icon name="pencil" /></span></button>
          <button class="button primary" onClick={() => setWizardStep(3)}>Next</button>
    </>
  );
  const misePane = () => (
    <>
      <div class="empty-mark" aria-hidden="true">autark</div>
          <div><h1>{state().mise.available ? "Choose mise" : "mise is required"}</h1><p>Autark runs every app through <button class="inline-link" onClick={() => openUrl("https://github.com/jdx/mise")}>mise</button> and the <code>mise</code> command is not available on this machine.</p></div>
          <section><h2>I already have mise</h2><p>Point Autark at the existing <code>mise.exe</code>.</p><Show when={state().mise.detected.length}><div class="mise-detected" role="list" aria-label="Detected mise"><For each={state().mise.detected}>{entry => <button class={`mise-detected-row ${state().mise.path === entry.path ? "selected" : ""}`} role="listitem" title={entry.path} disabled={busy()} onClick={() => void run(() => pickMise(entry.path))}><span title={entry.path}>{entry.path}</span><small>{calver(entry.version)}</small></button>}</For></div></Show><button class="button" disabled={busy()} onClick={() => void run(async () => { const path = await api.pickFile("Choose mise.exe", "exe"); return path ? api.setMisePath(path) : undefined; })}>Choose another mise.exe</button></section>
          <section><h2>Install it for Autark</h2><p>Autark downloads mise into its own folder and keeps it there. Nothing is installed machine-wide.</p><footer><span>Local folder: {state().mise.local_path}{state().mise.force_local ? " · Always use Autark's own mise" : ""}</span><button class="icon-button" aria-label="Change Autark folder" title="Change Autark folder" onClick={() => void chooseRoot()}><Icon name="pencil" /></button></footer><Show when={localInstalled()}><div class={`mise-detected-row ${localSelected() ? "selected" : ""}`} role="listitem"><button class="mise-pick" title={state().mise.local_path} disabled={busy()} onClick={() => void run(() => pickMise(state().mise.local_path))}><span title={state().mise.local_path}>{state().mise.local_path}</span><small>{calver(state().mise.version)}</small></button><button class="icon-button" aria-label="Remove Autark's mise" title="Remove Autark's mise" disabled={busy()} onClick={() => void run(() => api.removeBinEntry("mise.exe"))}><Icon name="trash" /></button></div></Show><Show when={!localInstalled()}><Show when={downloading()}><div class="mise-bar" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={misePercent() ?? 0}><span style={{ width: `${misePercent() ?? 0}%` }} /></div><small class="mise-progress">{misePercent() ?? 0}%</small></Show><button class="button primary" disabled={busy()} onClick={() => { setMiseInstalling(true); setBuffers(b => ({ ...b, "mise.exe": [] })); void run(() => api.installMise()); }}>Install</button></Show></section>
          <Show when={state().mise.available}><button class="button primary" disabled={busy()} onClick={() => setWizardStep(4)}>Next</button></Show>
    </>
  );
  const binPane = () => (
    <>
      <div class="empty-mark" aria-hidden="true">autark</div>
      <div><h1>{state().bin.available ? "Choose bin" : "bin is required"}</h1><p>Apps install their command-line tools with <button class="inline-link" onClick={() => openUrl("https://github.com/marcosnils/bin")}>bin</button>, and the <code>bin</code> command is not available on this machine.</p></div>
      <section><h2>I already have bin</h2><p>Point Autark at an existing <code>bin.exe</code>. Autark keeps its own bin config, so installs still land in <button class="inline-link" onClick={() => revealFile(state().bin.install_dir)}>{state().bin.install_dir}</button> instead of the folder that copy manages.</p>
          <Show when={state().bin.detected.length}><div class="mise-detected" role="list" aria-label="Detected bin"><For each={state().bin.detected}>{entry => <button class={`mise-detected-row ${state().bin.path === entry.path ? "selected" : ""}`} role="listitem" title={entry.path} disabled={busy()} onClick={() => void run(() => api.chooseBinPath(entry.path))}><span title={entry.path}>{entry.path}</span></button>}</For></div></Show>
          <button class="button" disabled={busy()} onClick={() => void run(async () => { const path = await api.pickFile("Choose bin.exe", "exe"); return path ? api.chooseBinPath(path) : undefined; })}>Choose another bin.exe</button></section>
      <section><h2>Install it for Autark</h2><p>Autark downloads bin into its own folder and keeps it there. Nothing is installed machine-wide.</p><footer><span>Local folder: {state().bin.local_path}</span><button class="icon-button" aria-label="Change Autark folder" title="Change Autark folder" onClick={() => void chooseRoot()}><Icon name="pencil" /></button></footer><Show when={state().bin.installed}><div class="mise-detected-row selected" role="listitem"><button class="mise-pick" title={state().bin.local_path} disabled={busy()} onClick={() => openBuiltin("bin.exe")}><span title={state().bin.local_path}>{state().bin.local_path}</span></button></div></Show><Show when={!state().bin.installed}><button class="button primary" disabled={busy()} onClick={() => { setBuffers(b => ({ ...b, "bin.exe": [] })); void run(() => api.installBin()); }}>Install bin</button></Show></section>
      <Show when={state().bin.available}><button class="button primary" disabled={busy()} onClick={() => setWizardStep(5)}>Next</button></Show>
    </>
  );
  const gitPane = () => (
    <>
      <div class="empty-mark" aria-hidden="true">autark</div>
      <div><h1>One more tool: git</h1><p>Autark installs <button class="inline-link" onClick={() => openUrl("https://git-scm.com")}>git</button> once, through its own mise, so it stays in the same folder as everything else.</p></div>
      <Show when={state().git.installed} fallback={
        <section><h2>Install git for Autark</h2><p>PortableGit lands in Autark's mise installs and is never added machine-wide.</p>
          <Show when={state().git.external}>{external => <div class="mise-detected" role="list" aria-label="Detected git"><div class="mise-detected-row" role="listitem"><span title={external().path}>{external().path}</span><small>{calver(external().version)}</small></div></div>}</Show>
          <button class="button primary" disabled={busy()} onClick={() => { setBuffers(b => ({ ...b, "git.exe": [] })); void run(() => api.installGit()); }}>Install git</button></section>
      }>
        <section><h2>git is ready</h2><div class="mise-detected" role="list" aria-label="Autark git"><div class="mise-detected-row selected" role="listitem"><button class="mise-pick" title={state().git.path ?? ""} disabled={busy()} onClick={() => openBuiltin("git.exe")}><span title={state().git.path ?? ""}>{state().git.path}</span><small>{calver(state().git.version)}</small></button></div></div></section>
      </Show>
      <Show when={!state().git.installed && state().git.external}>{external => <p class="market-unavailable">Autark keeps its own copy. The git at <button class="inline-link" onClick={() => revealFile(external().path)}>{external().path}</button> stays untouched.</p>}</Show>
      <button class="button primary" disabled={busy() || (!state().git.installed && !state().git.external)} onClick={() => { if (mockMode()) { setState(s => ({ ...s, settings: { ...s.settings, wizard_complete: true } })); return; } void run(() => api.saveSettings({ ...state().settings, wizard_complete: true }, false)); }}>Next</button>
    </>
  );
  type AppSettingsOperation = {
    description: string;
    applicable?: () => boolean;
    disabled: () => boolean;
    unavailableReason?: () => string | undefined;
    onConfirm: () => void;
  };
  const AppSettingsPage = (props: {
    name: () => string;
    targetId: () => string;
    backLabel: () => string;
    onBack: () => void;
    tabs: () => string[];
    currentTab: () => string;
    onTab: (tab: string) => void;
    tabLabel: (tab: string) => string;
    save?: { label?: string; visible: () => boolean; disabled: () => boolean; onSave: () => void };
    fields?: () => AppSetting[];
    renderField?: (field: AppSetting) => JSX.Element;
    beforeFields?: JSX.Element;
    alternate?: { when: () => boolean; content: JSX.Element };
    preferences?: {
      shortcut?: {
        description: string;
        disabled: () => boolean;
        busy: () => boolean;
        created: () => boolean;
        onCreate: () => void;
        autostart: () => boolean;
        setAutostart: (value: boolean) => void;
        background: () => boolean;
        setBackground: (value: boolean) => void;
      };
      startup?: { checked: () => boolean; onChange: (value: boolean) => void };
    };
    reinstall: AppSettingsOperation;
    uninstall: AppSettingsOperation;
  }) => {
    const [pending, setPending] = createSignal<{ operation: "reinstall" | "uninstall"; target: string } | null>(null);
    const [removeText, setRemoveText] = createSignal("");
    const cancelOperation = () => { setPending(null); setRemoveText(""); };
    const operationFor = (key: "reinstall" | "uninstall") => key === "reinstall" ? props.reinstall : props.uninstall;
    createEffect(() => {
      const target = props.targetId();
      const active = pending();
      if (active) {
        const operation = operationFor(active.operation);
        if (active.target !== target || operation.applicable?.() === false || operation.disabled() || operation.unavailableReason?.()) cancelOperation();
      }
    });
    const operationSection = (key: "reinstall" | "uninstall", title: string, label: string, operation: AppSettingsOperation, danger = false) => {
      const isPending = () => pending()?.operation === key && pending()?.target === props.targetId();
      const applicable = () => operation.applicable?.() ?? true;
      const unavailableReason = () => operation.unavailableReason?.();
      const confirm = () => {
        if (!isPending() || !applicable() || operation.disabled() || unavailableReason() || key === "uninstall" && removeText() !== "REMOVE") return;
        cancelOperation();
        operation.onConfirm();
      };
      return <Show when={applicable()}><section class="uninstall-section"><h2>{title}</h2><Show when={operation.description}><p>{operation.description}</p></Show>
        <button class={`button ${danger ? "danger-quiet" : ""}`} disabled={operation.disabled() || !!unavailableReason()} onClick={() => { if (applicable() && !operation.disabled() && !unavailableReason()) { setRemoveText(""); setPending({ operation: key, target: props.targetId() }); } }}>{label}</button>
        <Show when={unavailableReason()}>{reason => <p class="settings-muted">{reason()}</p>}</Show>
        <Show when={isPending() && applicable() && !unavailableReason()}>
          <div class={key === "uninstall" ? "inline-panel remove-panel" : "inline-panel"}>
            <p>Are you sure you want to {key === "reinstall" ? "reinstall" : "uninstall"} {props.name()}?</p>
            {key === "uninstall" && <label>Type REMOVE<input value={removeText()} onInput={e => setRemoveText(e.currentTarget.value)} /></label>}
            <div><button class="button" onClick={cancelOperation}>Cancel</button><button class={`button ${danger ? "danger" : "primary"}`} disabled={!applicable() || operation.disabled() || key === "uninstall" && removeText() !== "REMOVE"} onClick={confirm}>{key === "reinstall" ? "Reinstall" : "Remove"}</button></div>
          </div>
        </Show>
      </section></Show>;
    };
    return <section class="app-settings-page">
      <button class="back-button" onClick={props.onBack}>{props.backLabel()}</button>
      <div class="view-heading"><div><span class="eyebrow">{props.name().toUpperCase()}</span><h1>Settings</h1></div><Show when={props.save?.visible()}><button class="button primary" disabled={props.save?.disabled()} onClick={() => props.save?.onSave()}>{props.save?.label ?? "Save"}</button></Show></div>
      <nav class="settings-tabs" role="tablist" aria-label="App settings sections"><For each={props.tabs()}>{tab => <button class={`settings-tab ${props.currentTab() === tab ? "active" : ""}`} role="tab" aria-selected={props.currentTab() === tab} onClick={() => props.onTab(tab)}>{props.tabLabel(tab)}</button>}</For></nav>
      {props.currentTab() === "General" ? props.beforeFields : null}
      <Show when={props.alternate?.when() ?? false} fallback={<Show when={props.fields?.().length ?? false} fallback={<p class="quiet">No settings in this tab.</p>}>
        <div class="fields"><For each={props.fields?.() ?? []}>{field => props.renderField?.(field)}</For></div>
      </Show>}>{props.alternate?.content}</Show>
      <Show when={props.currentTab() === "General"}>
        <Show when={props.preferences?.shortcut}>{shortcut => <section class="preference-section"><h2>Shortcut</h2><p>{shortcut().description}</p>
          <button class="button" disabled={shortcut().disabled() || shortcut().busy()} onClick={shortcut().onCreate}>Create shortcut</button>
          <Show when={shortcut().created()}><small class="preference-note">Shortcut created on the desktop. The start options apply every time you open it.</small></Show>
          <label class="preference-toggle"><input type="checkbox" role="switch" checked={shortcut().autostart()} onChange={e => shortcut().setAutostart(e.currentTarget.checked)} /><span><b>Also start the app</b></span></label>
          <label class="preference-toggle"><input type="checkbox" role="switch" checked={shortcut().background()} onChange={e => shortcut().setBackground(e.currentTarget.checked)} /><span><b>Run hidden in the background</b></span></label>
        </section>}</Show>
        <Show when={props.preferences?.startup}>{startup => <section class="preference-section"><h2>Startup</h2><label class="preference-toggle"><input type="checkbox" role="switch" checked={startup().checked()} onChange={e => startup().onChange(e.currentTarget.checked)} /><span><b>Start when Autark starts</b></span></label></section>}</Show>
        {operationSection("reinstall", "Reinstall app", "Reinstall", props.reinstall)}
        {operationSection("uninstall", "Uninstall app", "Uninstall", props.uninstall, true)}
      </Show>
      <footer class="about"><span>Autark <b>v{version()}{import.meta.env.DEV ? " (dev)" : ""}</b></span><span>AGPL-3.0</span><button onClick={() => openUrl("https://github.com/verzly/autark")}>Source</button><button onClick={() => openUrl("https://github.com/verzly/autark-marketplace")}>Marketplace</button></footer>
    </section>;
  };
type AppMainAction = { id: string; label: () => string; className: () => string; visible: () => boolean; disabled: () => boolean; onClick: () => void; title?: () => string; icon?: "gear"; secondary?: boolean };
  type AppMainVersion =
    | { type: "builtin"; version: () => string | null; ownership: () => string }
    | { type: "marketplace"; appVersion: () => string | null; local: () => boolean; recipeVersion: () => string | null; updateAvailable: () => boolean; latestRecipeVersion: () => string | null; newerUpstream: () => boolean; upstreamVersion: () => string | null; preview: () => string | null };
  type AppMainMetadata =
    | { type: "builtin"; path: () => string | null; name: () => string }
    | { type: "marketplace"; root: () => string; id: () => string; appVersion: () => string | null; updateAvailable: () => boolean; latestVersion: () => string | null; upstreamVersion: () => string | null; local: () => boolean; recipeVersion: () => string | null; revealPath: () => void; checkUpdates: () => void };
  type AppMainLinks = { homepage?: () => string | null; license?: () => string | null; preview?: { visible: () => boolean; branch: () => string; disabled: () => boolean; appName: () => string; onRestore: () => void; onRefresh: () => void } };
// The output pane is a real shell: the backend keeps a ConPTY session, and xterm
// renders its startup header and PTY stream in one cursor and scrollback.
const AppTerminal = (props: {
  id: string;
  listenersReady: Promise<void>;
  active: () => boolean;
  slot: () => HTMLElement | undefined;
  registerSession: (appId: string, sessionId: string, write: (data: string) => void, onExit: () => void) => () => void;
  onReady: (id: string, term: import("@xterm/xterm").Terminal | undefined) => void;
  onHeader: (lines: string[]) => void;
  onError: (message: string) => void;
  onFailure: (id: string) => void;
}) => {
  const appId = props.id;
  let stage!: HTMLDivElement;
  let host!: HTMLDivElement;
  let live: import("@xterm/xterm").Terminal | undefined;
  let disposed = false;
  let observer: ResizeObserver | undefined;
  let input: { dispose: () => void } | undefined;
  let unregisterSession: (() => void) | undefined;
  let sessionId: string | undefined;
  let opened = false;
  let opening = false;
  let lastSize = "";
  let resizeQueue = Promise.resolve();
  let sessionDetached = false;
  let terminalOutputReady = false;
  let pendingTerminalOutput: string[] = [];
  let finishPendingWrite: (() => void) | undefined;
  const writeAndWait = (term: import("@xterm/xterm").Terminal, data: string) => new Promise<void>(resolve => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      if (finishPendingWrite === finish) finishPendingWrite = undefined;
      resolve();
    };
    finishPendingWrite = finish;
    if (disposed) finish();
    else term.write(data, finish);
  });
  const moveHost = () => {
    const active = props.active();
    const slot = props.slot();
    if (!host || !stage) return;
    const target = active ? slot : undefined;
    const parent = target?.isConnected ? target : stage;
    if (host.parentElement !== parent) parent.append(host);
  };
  const detachSession = (lateOpen = false) => {
    if (!sessionId || mockMode() || sessionDetached && !lateOpen) return;
    sessionDetached = true;
    void api.detachAppTerminal(sessionId).catch(() => {});
  };
  const disposeResources = () => {
    if (disposed) return;
    disposed = true;
    observer?.disconnect();
    observer = undefined;
    input?.dispose();
    input = undefined;
    unregisterSession?.();
    unregisterSession = undefined;
    pendingTerminalOutput = [];
    finishPendingWrite?.();
    if (live) props.onReady(appId, undefined);
    live?.dispose();
    live = undefined;
    detachSession();
    if (host?.isConnected) host.remove();
  };
  const fail = (message: string) => {
    if (disposed) return;
    props.onError(message);
    disposeResources();
    props.onFailure(appId);
  };
  onCleanup(disposeResources);
  createEffect(moveHost);
  // xterm only takes keystrokes while its hidden textarea has focus, so the pane
  // keeps a handle it can focus again after the shell prints.
  onMount(() => { void initialize(); });
  // Check the launcher's own release once per start, so About already knows
  // whether an update exists instead of waiting for a manual button press.
  onMount(() => { void checkAutarkUpdate(); });
  const initialize = async () => {
    try {
      const [{ Terminal }, { FitAddon }] = await Promise.all([
        import("@xterm/xterm"),
        import("@xterm/addon-fit"),
      ]);
      if (disposed) return;
      const term = new Terminal({
        fontFamily: '"Cascadia Mono", Consolas, monospace',
        fontSize: 12.5,
        lineHeight: 1.35,
        cursorBlink: true,
        scrollback: 5000,
        windowsPty: { backend: "conpty" },
        theme: {
          background: "#000000",
          foreground: "#d7d7d7",
          cursor: "#d0aa61",
          selectionBackground: "#2f2a1e",
        },
      });
      live = term;
      const fit = new FitAddon();
      term.loadAddon(fit);
      term.open(host);
      // The window owns F5/F11/F12 and the devtools chords; returning false lets the
      // WebView handle them instead of the shell swallowing and preventing them.
      term.attachCustomKeyEventHandler(event => {
        if (event.type !== "keydown") return true;
        const windowKey = ["F5", "F11", "F12"].includes(event.key)
          || (event.ctrlKey && event.shiftKey && ["I", "J", "R"].includes(event.key.toUpperCase()));
        return !windowKey;
      });
      props.onReady(appId, term);
      input = term.onData(data => {
        if (!disposed && sessionId && !mockMode()) void api.writeAppTerminal(sessionId, data).catch(e => { if (!disposed) props.onError(errText(e)); });
      });
      const start = async () => {
        if (disposed || opening || opened) return;
        fit.fit();
        if (host.clientWidth <= 0 || host.clientHeight <= 0 || term.cols <= 0 || term.rows <= 0) return;
        lastSize = `${term.cols}x${term.rows}`;
        if (mockMode()) { opened = true; return; }
        opening = true;
        try { await props.listenersReady; }
        catch (e) { fail(errText(e)); opening = false; return; }
        if (disposed) { opening = false; return; }
        sessionId = crypto.randomUUID();
        const write = (data: string) => {
          if (disposed) return;
          if (terminalOutputReady) term.write(data);
          else pendingTerminalOutput.push(data);
        };
        const exit = () => fail("Terminal session ended. Reopen this app to start a new shell.");
        unregisterSession = props.registerSession(appId, sessionId, write, exit);
        try {
          const openCols = term.cols, openRows = term.rows;
          const terminal = await api.openAppTerminal(appId, sessionId, openCols, openRows);
          if (disposed) { detachSession(true); return; }
          if (terminal.session_id !== sessionId) {
            // A console that still runs a job (the app outlived its page) is adopted:
            // keep the live session id and replay its output into this model.
            unregisterSession?.();
            sessionId = terminal.session_id;
            sessionDetached = false;
            unregisterSession = props.registerSession(appId, sessionId, write, exit);
          }
          props.onHeader(terminal.header);
          if (terminal.header.length > 0) await writeAndWait(term, `${terminal.header.join("\r\n")}\r\n`);
          if (disposed) return;
          if (terminal.output) await writeAndWait(term, terminal.output);
          if (disposed) return;
          while (pendingTerminalOutput.length > 0) {
            const output = pendingTerminalOutput.splice(0).join("");
            await writeAndWait(term, output);
            if (disposed) return;
          }
          terminalOutputReady = true;
          await api.readyAppTerminal(sessionId);
          if (disposed) return;
          opened = true;
          if (props.active()) term.focus();
          if (term.cols > 0 && term.rows > 0 && (term.cols !== openCols || term.rows !== openRows)) {
            const cols = term.cols, rows = term.rows;
            lastSize = `${cols}x${rows}`;
            resizeQueue = resizeQueue.then(() => disposed ? undefined : api.resizeAppTerminal(sessionId!, cols, rows)).catch(e => { if (!disposed) props.onError(errText(e)); });
          }
        } catch (e) {
          fail(errText(e));
        } finally { opening = false; }
      };
      const resize = () => {
        if (disposed || opened && host.parentElement === stage || !props.active() && opened) return;
        if (host.clientWidth <= 0 || host.clientHeight <= 0) return;
        fit.fit();
        const size = `${term.cols}x${term.rows}`;
        if (!size.startsWith("0") && size !== lastSize) {
          lastSize = size;
          if (opened && !mockMode() && sessionId) {
            const [cols, rows] = size.split("x").map(Number);
            resizeQueue = resizeQueue.then(() => disposed ? undefined : api.resizeAppTerminal(sessionId!, cols, rows)).catch(e => { if (!disposed) props.onError(errText(e)); });
          } else void start();
        }
      };
      await new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
      if (disposed) return;
      observer = new ResizeObserver(resize);
      observer.observe(host);
      resize();
    } catch (e) {
      fail(errText(e));
    }
  };
  return <div class="terminal-instance" ref={stage}><div class="terminal" ref={host} onClick={() => live?.focus()} /></div>;
};

  const terminalBufferText = (term: import("@xterm/xterm").Terminal | undefined) => {
  if (!term) return "";
  const buffer = term.buffer.active;
  const lines = Array.from({ length: buffer.length }, (_, index) => buffer.getLine(index)?.translateToString(true) ?? "");
  while (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  return lines.join("\n");
};

const AppMainPage = (props: {
    id: () => string;
    terminal?: () => import("@xterm/xterm").Terminal | undefined;
    name: () => string;
    badge: { src: () => string | null; fallback: () => string; hue?: () => number };
    version: AppMainVersion;
    links?: AppMainLinks;
    status?: { phase: () => Phase; step: () => { index: number; total: number; name: string } | null; elapsed: () => number | null };
    backLabel: string;
    onBack: () => void;
    settingsLabel: string;
    onSettings: () => void;
    actions: () => AppMainAction[];
    collapse?: () => boolean;
    panels?: JSX.Element;
    faq: () => AppState["faq"];
    metadata: AppMainMetadata;
    onTerminalSlot: (id: string, slot: HTMLElement | undefined) => void;
  }) => {
  const [outputSlot, setOutputSlot] = createSignal<HTMLDivElement>();
  let registeredId: string | undefined;
  createEffect(() => {
    const id = props.id();
    const slot = outputSlot();
    if (!slot || !id) return;
    if (registeredId && registeredId !== id) props.onTerminalSlot(registeredId, undefined);
    registeredId = id;
    props.onTerminalSlot(id, slot);
  });
  onCleanup(() => { if (registeredId) props.onTerminalSlot(registeredId, undefined); });
  return (
    <section class="app-view">
      <div class="app-header"><div class="app-title"><span class="badge large" style={props.badge.hue ? { "--hue": props.badge.hue() } : undefined}><Show when={props.badge.src()} fallback={props.badge.fallback()}>{src => <img src={src()} alt="" />}</Show></span><div><h1>{props.name()}</h1><div class="version-line">
        {props.version.type === "builtin" ? <>version {props.version.version() ?? "unknown"} · {props.version.ownership()}</> : <>
          {props.version.appVersion() ? <>app <span title={props.version.appVersion() ?? undefined}>{shortVersion(props.version.appVersion())}</span></> : "app version unknown"} · {props.version.local() ? "local" : <>latest {shortVersion(props.version.upstreamVersion()) ?? "unknown"} · recipe {props.version.recipeVersion() ?? "not installed"}</>}
          <Show when={!props.version.local() && (props.version.updateAvailable() || props.version.newerUpstream())}> · <span class="update-pill">update</span></Show>
          <Show when={props.version.preview()}>{preview => <> · <span class="preview-pill">preview ({preview()})</span></>}</Show>
        </>}
      </div></div></div>
       <Show when={props.links}><div class="links">
        <Show when={props.links?.homepage?.()}>{homepage => <button onClick={() => openUrl(homepage()!)}>Homepage ↗</button>}</Show>
        <Show when={props.links?.license?.()}>{license => <span>{license()}</span>}</Show>
        <Show when={props.links?.preview?.visible()}><div class="preview-actions"><button class="button" disabled={props.links?.preview?.disabled()} onClick={() => props.links?.preview?.onRestore()}>Restore to stable</button><button class="reload-button" disabled={props.links?.preview?.disabled()} aria-label={`Refresh ${props.links?.preview?.appName()} from ${props.links?.preview?.branch()}`} title={`Refresh the recipe from ${props.links?.preview?.branch()} without running setup`} onClick={() => props.links?.preview?.onRefresh()}><Icon name="reload" /></button></div></Show>
       </div></Show>
      </div>
      <Show when={props.status}>{status => <div class="status-line"><span class={`dot ${status().phase()}`} /><Show when={working(status().phase())}><span class="progress"><i /></span></Show><span class="phase-label">{status().step() ? `(${status().step()?.index}/${status().step()?.total}) ${status().step()?.name}` : status().phase().replace("_", " ")}</span><Show when={working(status().phase()) && status().elapsed() != null}><span class="elapsed">run {duration(status().elapsed()!)}</span></Show></div>}</Show>
      <div class="actions"><button class="button icon-only" aria-label={props.backLabel} title={props.backLabel} onClick={props.onBack}><Icon name="back" /></button><button class="button icon-only" aria-label={props.settingsLabel} title="Settings" onClick={props.onSettings}><Icon name="gear" /></button>
         <For each={props.actions()}>{item => <Show when={item.visible() && !(props.collapse?.() && item.secondary)}><button class={`button ${item.className()}`} disabled={item.disabled()} title={item.title?.()} onClick={item.onClick}><Show when={item.icon}><Icon name={item.icon!} /></Show>{item.label()}</button></Show>}</For>
        <Show when={props.collapse?.() && props.actions().some(item => item.secondary && item.visible())}><details class="action-menu"><summary class="button icon-only" aria-label="More actions" title="More actions"><Icon name="menu" /></summary><div class="action-menu-list" role="menu"><For each={props.actions().filter(item => item.secondary && item.visible())}>{item => <button class="action-menu-item" role="menuitem" disabled={item.disabled()} title={item.title?.()} onClick={event => { item.onClick(); event.currentTarget.closest("details")?.removeAttribute("open"); }}>{item.label()}</button>}</For></div></details></Show>
      </div>
      {props.panels}
      <div class="app-tabs" role="tablist">
        <button class={`app-tab ${props.faq().length === 0 || appTab() === "output" ? "active" : ""}`} role="tab" aria-selected={props.faq().length === 0 || appTab() === "output"} onClick={() => setAppTab("output")}>Output</button>
        <Show when={props.faq().length > 0}><button class={`app-tab ${appTab() === "faq" ? "active" : ""}`} role="tab" aria-selected={appTab() === "faq"} onClick={() => setAppTab("faq")}>FAQ</button></Show>
        <Show when={props.faq().length === 0 || appTab() === "output"}><button class="app-tab app-tab-end" onClick={() => { const term = props.terminal?.(); const text = term?.getSelection() || terminalBufferText(term); if (text) void run(() => navigator.clipboard.writeText(text)); }}>Copy</button><button class="app-tab app-tab-clear" onClick={() => props.terminal?.()?.clear()} >Clear</button></Show>
      </div>
      <Show when={props.faq().length > 0 && appTab() === "faq"}><section class="faq"><For each={props.faq()}>{item => <details class="faq-item"><summary>{item.question}</summary><p>{item.answer}</p></details>}</For></section></Show>
       {/* The persistent shell moves into this slot only while Output is visible. */}
       <section class="output-section" hidden={props.faq().length > 0 && appTab() === "faq"}><div class="output-wrap"><div class="output terminal-wrap" ref={setOutputSlot} /></div></section>
      <footer class="metadata">{props.metadata.type === "builtin" ? <><span>{props.metadata.path() ?? "not resolved"}</span><code>{props.metadata.name()}</code></> : <>
        <button title={props.metadata.root() + "\\apps\\" + props.metadata.id()} onClick={props.metadata.revealPath}>{`${props.metadata.root()}\\apps\\${props.metadata.id()}`}</button>
        <span>{props.metadata.appVersion() ? <>app <span title={props.metadata.appVersion() ?? undefined}>{shortVersion(props.metadata.appVersion())}</span></> : "app version unknown"}</span>
        <Show when={!props.metadata.local()}><span>latest {shortVersion(props.metadata.upstreamVersion()) ?? "unknown"}</span></Show>
         <span>{props.metadata.local() ? "local" : <>recipe {props.metadata.recipeVersion() ?? "not installed"} → {props.metadata.latestVersion() ?? "unknown"}</>}{props.metadata.local() ? null : <button class="check-button" title="Check the marketplace for a newer version" onClick={props.metadata.checkUpdates}>(check)</button>}</span>
        <code>{props.metadata.id()}</code>
      </>}</footer>
    </section>
  );
};
  return <div class={`app ${state().settings.animations ? "" : "no-animation"}`}>
    <header class="chrome" data-tauri-drag-region>
      <Show when={!setupRequired() && !miseScreen()}>
      <button class={`gear ${settingsOpen() ? "selected" : ""}`} aria-label="Settings" title="Settings (right click to jump to a section)" aria-pressed={settingsOpen()} onClick={() => {
        setSettingsMenu(null); setTerminalMenu(null); closeMarketplaceMenu();
        if (!settingsOpen()) openSettings("General");
      }} onContextMenu={e => {
        e.preventDefault();
        if (settingsMenu()) { setSettingsMenu(null); return; }
        const rect = e.currentTarget.getBoundingClientRect();
        setTerminalMenu(null); closeMarketplaceMenu();
        setSettingsMenu({ x: rect.left, y: rect.bottom + 6 });
      }} onDblClick={() => {
        if (settingsOpen()) {
          const target = settingsReturn() ?? AUTARK_TAB;
          setSettingsOpen(false); setActive(target); setChooser(false); setAppSettingsOpen(null);
        }
      }}><Icon name="menu" /></button>
      <button class={`add-tab marketplace-tab ${chooser() ? "selected" : ""}`} aria-label="Open marketplace" title="Open the marketplace (right click to pick a section or catalogue)" aria-pressed={chooser()} onClick={() => (chooser() ? hideChooser() : showChooser())} onContextMenu={e => {
        e.preventDefault();
        if (marketplaceMenu()) { closeMarketplaceMenu(); return; }
        const rect = e.currentTarget.getBoundingClientRect();
        setTerminalMenu(null); setForceTerminalConfirm(false);
        setSettingsMenu(null);
        setMarketplaceMenu({ x: rect.left, y: rect.bottom + 6 });
      }}><Icon name="gridPlus" /></button>
      <button class="add-tab terminal-launch" aria-label="Open terminal" title="Open the Autark terminal (right click to pick the shell)" onClick={openTerminal} onContextMenu={e => {
        e.preventDefault();
        const rect = e.currentTarget.getBoundingClientRect();
        if (marketplaceMenu()) closeMarketplaceMenu();
        setSettingsMenu(null);
        setTerminalMenu(terminalMenu() ? null : { x: rect.left, y: rect.bottom + 6 });
      }}>&gt;_</button>
      <div class="tabs" role="tablist" aria-label="Open apps">
        <For each={openIds()}>{id => {
          const app = () => state().apps.find(a => a.id === id);
          return <button class={`tab ${active() === id && !settingsOpen() ? "active" : ""}`} role="tab" aria-selected={active() === id && !settingsOpen()} onClick={() => selectTab(id)}>
            <span class="badge" style={{ "--hue": hue(id) }}><Show when={app()?.icon_data} fallback={id[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><span class="tab-name">{app()?.name ?? id}</span>
            <span class={`dot ${tabDot(app())}`} />
            <span class="tab-close" role="button" aria-label={`Close ${app()?.name ?? id}`} onClick={e => closeTab(id, e)}><Icon name="close" /></span>
          </button>;
        }}</For>
        <For each={builtinTabs()}>{name => <button class={`tab ${active() === name && !settingsOpen() ? "active" : ""}`} role="tab" aria-selected={active() === name && !settingsOpen()} onClick={() => openBuiltin(name)}><span class="badge" style={{ "--hue": hue(name) }}><Show when={builtinLogo(name)} fallback={builtinName(name)[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><span class="tab-name">{builtinName(name)}</span><span class="tab-close" role="button" aria-label={`Close ${builtinName(name)}`} onClick={e => closeBuiltin(name, e)}><Icon name="close" /></span></button>}</For>
        <Show when={autarkTab()}><button class={`tab autark-tab ${active() === AUTARK_TAB && !settingsOpen() ? "active" : ""}`} role="tab" aria-selected={active() === AUTARK_TAB && !settingsOpen()} onClick={() => selectTab(AUTARK_TAB)}>
          <span class="autark-tab-mark" aria-hidden="true">a</span><span class="tab-name">Autark</span>
          <span class="tab-close" role="button" aria-label="Close Autark" onClick={e => closeAutarkTab(e)}><Icon name="close" /></span>
        </button></Show>
      </div>
      <Show when={!autarkTab()}><button class="add-tab" aria-label="New tab" onClick={() => { setAutarkTab(true); setActive(AUTARK_TAB); setChooser(false); setSettingsOpen(false); }}>+</button></Show>
      </Show>
      <div class="chrome-space" data-tauri-drag-region />
      <div class="window-controls">
        <button aria-label="Minimize" onClick={() => void windowAction("minimize")}><Icon name="min" /></button>
        <button aria-label="Maximize" onClick={() => void windowAction("maximize")}><Icon name="max" /></button>
        <button class="close-window" aria-label="Close" onClick={() => void windowAction("close")}><Icon name="close" /></button>
      </div>
    </header>
    <Show when={settingsMenu()}>{menu => (
      <div class="terminal-menu settings-menu" role="menu" aria-label="Settings sections" style={{ left: `${menu().x}px`, top: `${menu().y}px` }} onMouseDown={e => e.stopPropagation()}>
        <span class="terminal-menu-head">Settings</span>
        <For each={SETTINGS_TABS}>{tab =>
          <button role="menuitemradio" aria-checked={settingsOpen() && settingsTab() === tab} onMouseDown={e => e.stopPropagation()} onClick={() => { setSettingsMenu(null); openSettings(tab); }}>
            <span class="terminal-menu-check">{settingsOpen() && settingsTab() === tab ? "\u2713" : ""}</span>
            <span>{tab}</span>
          </button>
        }</For>
      </div>
    )}</Show>
    <Show when={terminalMenu()}>{menu => {
      const pick = (value: string, label: string) => {
        const missing = () => (value === "sh" && !state().terminal.sh) || (value === "bash" && !state().terminal.bash);
        return <button role="menuitemradio" aria-checked={state().settings.terminal === value} disabled={missing()} onMouseDown={e => e.stopPropagation()} onClick={() => { setTerminal(value); if (terminalSessions.size === 0) setTerminalMenu(null); }}>
          <span class="terminal-menu-check">{state().settings.terminal === value ? "\u2713" : ""}</span>
          <span>{label}</span>
          <Show when={missing()}><small>not found</small></Show>
        </button>;
      };
      const themePick = (value: string, label: string) =>
        <button role="menuitemradio" aria-checked={state().settings.terminal_theme === value} onMouseDown={e => e.stopPropagation()} onClick={() => setTerminalTheme(value)}>
          <span class="terminal-menu-check">{state().settings.terminal_theme === value ? "\u2713" : ""}</span>
          <span>{label}</span>
        </button>;

      return <div class="terminal-menu" role="menu" aria-label="Terminal shell" style={{ left: `${menu().x}px`, top: `${menu().y}px` }} onMouseDown={e => e.stopPropagation()}>
        <span class="terminal-menu-head">Terminal</span>
        <Show when={terminalSwitchFrom()}>
          <div class="terminal-switch-warning" role="status">
            <p>Default terminal type changed. Open tabs keep their previous shell.</p>
            <div><button class="button primary" onClick={() => void applyTerminalTypeToTabs()}>Update open tabs</button></div>
          </div>
        </Show>
        {pick("system", "System default")}
        {pick("powershell", "PowerShell")}
        {pick("cmd", "cmd")}
        {pick("sh", "sh")}
        {pick("bash", "bash")}
        <small class="terminal-menu-note">System default uses bash when git is installed.</small>
        <div class="terminal-menu-sep" />
        <span class="terminal-menu-head">Prompt</span>
        <Show when={terminalThemeSwitchFrom()}>
          <div class="terminal-switch-warning" role="status">
            <p>Prompt style changed. Open tabs keep their previous prompt.</p>
            <div><button class="button primary" onClick={() => void applyTerminalThemeToTabs()}>Update open tabs</button></div>
          </div>
        </Show>
        {themePick("shell", "Shell default")}
        {themePick("autark", "Autark theme")}
        <button role="menuitemradio" aria-checked={state().settings.terminal_theme === "custom"} onMouseDown={e => e.stopPropagation()} onClick={() => openPromptEditor()}>
          <span class="terminal-menu-check">{state().settings.terminal_theme === "custom" ? "\u2713" : ""}</span>
          <span>Custom…</span>
        </button>
        <div class="terminal-menu-sep" />
        <button role="menuitemcheckbox" aria-checked={state().settings.force_terminal_operations} onClick={() => state().settings.force_terminal_operations ? setForceTerminal(false) : setForceTerminalConfirm(true)}>
          <span class="terminal-menu-check">{state().settings.force_terminal_operations ? "\u2713" : ""}</span>
          <span>Force this terminal for operations</span>
        </button>
        <small class="terminal-menu-note">Commands open in a window that outlives Autark.</small>
        <Show when={forceTerminalConfirm()}>
          <div class="terminal-menu-confirm">
            <p>Every command, an app start included, opens its own window and keeps it open after Autark exits. Autark cannot show that output in its log, a multi-step install opens several windows, and closing a window before the command finishes marks the operation failed.</p>
            <div><button class="button" onClick={() => setForceTerminalConfirm(false)}>Cancel</button><button class="button primary" onClick={() => { setForceTerminalConfirm(false); setForceTerminal(true); }}>Enable</button></div>
          </div>
        </Show>
      </div>;
    }}</Show>
    <Show when={marketplaceMenu()}>{menu => {
      const browse = (value: "builtin" | "marketplace" | "local", label: string, disabled = false) =>
        <button role="menuitemradio" aria-checked={marketFilter() === value} disabled={disabled} onMouseDown={e => e.stopPropagation()} onClick={() => { if (disabled) return; setMarketFilter(value); if (!chooser()) showChooser(); closeMarketplaceMenu(); }}>
          <span class="terminal-menu-check">{marketFilter() === value ? "\u2713" : ""}</span>
          <span>{label}</span>
          <Show when={disabled}><small>off</small></Show>
        </button>;
      const catalogue = (value: string, label: string) =>
        <button role="menuitemradio" aria-checked={marketplaceChannel() === value} onMouseDown={e => e.stopPropagation()} onClick={() => { if (setChannel(value)) closeMarketplaceMenu(); }}>
          <span class="terminal-menu-check">{marketplaceChannel() === value ? "\u2713" : ""}</span>
          <span>{label}</span>
        </button>;
      return <div class="terminal-menu marketplace-menu" role="menu" aria-label="Marketplace" style={{ left: `${menu().x}px`, top: `${menu().y}px` }} onMouseDown={e => e.stopPropagation()}>
        <span class="terminal-menu-head">Sections</span>
        {browse("builtin", "Built-in")}
        {browse("marketplace", "Marketplace")}
        {browse("local", "Apps", !state().settings.experimental_local_apps)}
        <div class="terminal-menu-sep" />
        <span class="terminal-menu-head">Catalogue</span>
        {catalogue("stable", "Stable")}
        {catalogue("insider", "Insider")}
        {catalogue("dev", "Dev")}
        <Show when={state().settings.developer_mode}>
          <button role="menuitem" onMouseDown={e => e.stopPropagation()} onClick={() => { closeMarketplaceMenu(); pickBranch(); }}>
            <span class="terminal-menu-check">{customChannel() ? "\u2713" : ""}</span>
            <span>Custom branch…</span>
          </button>
        </Show>
        <Show when={pendingChannel()}>
          <div class="terminal-switch-warning" role="status">
            <p>The Insider and Dev catalogues carry recipes that are not published yet. They can install or update apps with unfinished changes. Continue?</p>
            <div><button class="button" onClick={() => setPendingChannel(null)}>Cancel</button><button class="button primary" onClick={() => { const target = pendingChannel(); closeMarketplaceMenu(); if (target) setChannel(target, true); }}>Continue</button></div>
          </div>
        </Show>
      </div>;
    }}</Show>
    <Show when={promptEditor()}>{draft => (
      <div class="backdrop" tabIndex={-1} onKeyDown={e => { if (e.key === "Escape") closePromptEditor(); }} onClick={e => { if (e.target === e.currentTarget) closePromptEditor(); }}>
        <div class="dialog prompt-editor" role="dialog" aria-modal="true" aria-labelledby="prompt-editor-title">
          <div class="dialog-title">
            <div><span class="eyebrow">TERMINAL</span><h2 id="prompt-editor-title">Custom prompt</h2></div>
            <button class="icon-button" aria-label="Close prompt editor" onClick={() => closePromptEditor()}><Icon name="close" /></button>
          </div>
          <div class="prompt-grid">
            <label class="field"><span>Symbol</span><div class="field-control"><input class="search" maxLength={3} value={draft().symbol} onInput={e => updatePromptDraft({ symbol: e.currentTarget.value })} /></div></label>
            <label class="field"><span>User colour</span><div class="field-control color-field"><input type="color" value={draft().user_color} onInput={e => updatePromptDraft({ user_color: e.currentTarget.value })} /><code>{draft().user_color}</code></div></label>
            <label class="field"><span>Path colour</span><div class="field-control color-field"><input type="color" value={draft().path_color} onInput={e => updatePromptDraft({ path_color: e.currentTarget.value })} /><code>{draft().path_color}</code></div></label>
            <label class="field"><span>Symbol colour</span><div class="field-control color-field"><input type="color" value={draft().symbol_color} onInput={e => updatePromptDraft({ symbol_color: e.currentTarget.value })} /><code>{draft().symbol_color}</code></div></label>
          </div>
          <label class="preference-toggle"><input type="checkbox" role="switch" checked={draft().blank_line} onChange={e => updatePromptDraft({ blank_line: e.currentTarget.checked })} /><span><b>Blank line before the prompt</b></span></label>
          <label class="preference-toggle"><input type="checkbox" role="switch" checked={draft().symbol_new_line} onChange={e => updatePromptDraft({ symbol_new_line: e.currentTarget.checked })} /><span><b>Symbol on its own line</b></span></label>
          <div class="prompt-preview-block">
            <span class="eyebrow">PREVIEW</span>
            <div class="prompt-preview">
              <Show when={draft().blank_line}><div>&nbsp;</div></Show>
              <div>
                <span style={{ color: draft().user_color }}>dev@DEV-PC</span>{" "}
                <span style={{ color: draft().path_color }}>D:\program\Autark</span>
                <Show when={!draft().symbol_new_line}> <span style={{ color: draft().symbol_color }}>{draft().symbol.trim() || "$"}</span></Show>
              </div>
              <Show when={draft().symbol_new_line}><div><span style={{ color: draft().symbol_color }}>{draft().symbol.trim() || "$"}</span></div></Show>
            </div>
          </div>
          <div class="prompt-editor-actions">
            <button class="button" onClick={() => closePromptEditor()}>Cancel</button>
            <button class="button primary" onClick={() => savePromptTheme(draft())}>Save</button>
          </div>
        </div>
      </div>
    )}</Show>
    <main class="card">
      <Show when={setupRequired() || miseScreen()} fallback={<>
      <Show when={settingsOpen()}><section class="settings-view">
        <button class="back-button" onClick={() => { const target = settingsReturn() ?? AUTARK_TAB; setSettingsOpen(false); setActive(target); setChooser(false); setAppSettingsOpen(null); }}>← back to homepage</button>
        <div class="view-heading"><div><span class="eyebrow">AUTARK</span><h1>Settings</h1></div></div>
        <nav class="settings-tabs" role="tablist" aria-label="Settings sections">
          <For each={SETTINGS_TABS}>{tab => <button class={`settings-tab ${settingsTab() === tab ? "active" : ""}`} role="tab" aria-selected={settingsTab() === tab} onClick={() => setSettingsTab(tab)}>{tab}</button>}</For>
        </nav>
        <div class="settings-content">
        <Show when={settingsTab() === "General"}>
        <section class="setting-row"><div><h2>Root folder</h2><p>Apps and managed tools live here.</p><button class="path" onClick={() => reveal("root")}>{state().settings.root}</button></div><button class="button" disabled={state().busy} onClick={() => void changeRoot()}>Change</button></section>
        <section class="setting-row"><div><h2>mise</h2><p>{state().mise.path ?? "not resolved"}{state().mise.version ? ` · ${state().mise.version}` : ""}</p></div><button class="button" disabled={state().busy} onClick={() => { setMiseScreen(true); setSettingsOpen(false); setActive(null); setChooser(false); }}>Change</button></section>
        <section class="preference-section"><h2>Terminal</h2><p>The &gt;_ button opens this shell in the Autark folder. System default uses bash when git is available.</p>
          <div class="market-filters" role="group" aria-label="Terminal shell">
            <For each={[["system", "System default"], ["powershell", "PowerShell"], ["cmd", "cmd"], ["sh", "sh"], ["bash", "bash"]] as const}>{([value, label]) => {
              const missing = () => (value === "sh" && !state().terminal.sh) || (value === "bash" && !state().terminal.bash);
              return <button class={`market-filter ${state().settings.terminal === value ? "active" : ""}`} aria-pressed={state().settings.terminal === value} disabled={missing()} title={missing() ? `${label} was not found on this machine` : `Open ${label}`} onClick={() => setTerminal(value)}>{label}</button>;
            }}</For>
          </div>
        </section>
        <section class="preference-section"><h2>App actions</h2><p>A recipe can declare actions next to Start and Open. They are secondary, so they stay together by default.</p>
          <label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.collapse_actions} onChange={e => setGlobalPref("collapse_actions", e.currentTarget.checked)} /><span><b>Group them in a menu</b><small>On: one menu button in the app header holds them. Off: each action gets its own button.</small></span></label>
        </section>
        <section class="preference-section"><h2>Reset Autark</h2><p>Deletes the marketplace clone, runtime tools and every installed app in the Autark folder, then starts the wizard again.</p>
          <Show when={!resetConfirm()}><button class="button" disabled={state().busy} onClick={() => { setResetText(""); setResetConfirm(true); }}>Reset Autark</button></Show>
          <Show when={resetConfirm()}><div class="inline-panel remove-panel"><p class="danger-note">This deletes every user setting, preference and file inside the Autark folder.</p><label>Type RESET<input value={resetText()} onInput={e => setResetText(e.currentTarget.value)} /></label><div><button class="button" onClick={() => setResetConfirm(false)}>Cancel</button><button class="button primary" disabled={state().busy || resetText() !== "RESET"} onClick={() => { setResetConfirm(false); setWizardStep(1); const after = () => { setMiseScreen(false); setSettingsOpen(false); setChooser(false); setAppSettingsOpen(null); setActive(null); setBuffers({}); }; if (mockMode()) { setState(s => ({ ...s, settings: { ...s.settings, wizard_complete: false } })); after(); } else { setResetting(true); void run(() => api.resetAutark("RESET")).then(after); } }}>Confirm</button></div></div></Show>
        </section>
         <section class="setting-row"><div><h2>Settings file</h2><p>Portable launcher preferences.</p><button class="path" onClick={() => reveal("settings")}>{state().settings_path}</button></div></section>
          <section class="preference-section window-preferences"><h2>Window</h2>
            <section class="setting-row"><label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.tray_enabled} onChange={e => setGlobalPref("tray_enabled", e.currentTarget.checked)} /><span><b>Tray icon</b><small>Keep Autark in the notification area.</small></span></label></section>
            <section class="setting-row"><label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.start_with_windows} disabled={!state().settings.tray_enabled} onChange={e => setGlobalPref("start_with_windows", e.currentTarget.checked)} /><span><b>Start with Windows</b><small>Starts hidden in the tray when you sign in.</small><Show when={!state().settings.tray_enabled}><small class="preference-note warning-note">Needs the tray icon.</small></Show></span></label></section>
            <section class="setting-row"><label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.close_to_tray} disabled={!state().settings.tray_enabled} onChange={e => setGlobalPref("close_to_tray", e.currentTarget.checked)} /><span><b>Close to tray</b><small>The X button hides the window instead of quitting.</small><Show when={!state().settings.tray_enabled}><small class="preference-note warning-note">Needs the tray icon.</small></Show></span></label></section>
          </section>
        </Show>
        <Show when={settingsTab() === "Display"}>
          <section class="preference-section"><h2>Animations</h2><p>Turn the animated wordmark off to keep Autark as light as possible.</p>
            <div class="market-filters">
              <button class={`market-filter ${!state().settings.animations ? "active" : ""}`} aria-pressed={!state().settings.animations} onClick={() => setGlobalPref("animations", false)}>Performance</button>
              <button class={`market-filter ${state().settings.animations ? "active" : ""}`} aria-pressed={state().settings.animations} onClick={() => setGlobalPref("animations", true)}>Optimized</button>
            </div>
          </section>
        </Show>
        <Show when={settingsTab() === "Experimental"}>
           <section class="preference-section"><h2>Experimental</h2>
             <label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.experimental_local_apps} onChange={e => e.currentTarget.checked ? setLocalAppsConfirm(true) : setGlobalPref("experimental_local_apps", false)} /><span><b>Local apps</b><small>Allow apps from manifests you supply.</small><small class="preference-note warning-note">Local app manifests can run commands on this machine.</small></span></label>
            <Show when={localAppsConfirm() && !state().settings.experimental_local_apps}><div class="inline-panel"><p>Local apps run setup commands from a file you supply. Only add manifests you trust.</p><div><button class="button" onClick={() => setLocalAppsConfirm(false)}>Cancel</button><button class="button primary" onClick={enableLocalApps}>Enable local apps</button></div></div></Show>
          </section>
          <section class="preference-section"><h2>Built-ins</h2>
                        <label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.force_local_mise} onChange={e => setGlobalPref("force_local_mise", e.currentTarget.checked)} /><span><b>Always use Autark's own mise</b><small>Ignore the mise on this machine and require Autark's own copy.</small></span></label>
            <label class="preference-toggle"><input type="checkbox" role="switch" checked={state().mise.bin_in_path} onChange={e => void run(() => api.setBinPath(e.currentTarget.checked))} /><span><b>Add Autark's bin folder to PATH</b><small>{state().mise.bin_path}</small></span></label>
          </section>
          <p class="settings-muted">Experimental features may change or break.</p>
        </Show>
        <Show when={settingsTab() === "Apps"}>
        <section class="setting-row"><div><h2>Marketplace</h2><p>{state().marketplace.exists ? <button class="path" onClick={() => reveal("marketplace")}>{state().marketplace.path}</button> : "Marketplace has not been loaded."}</p><Show when={state().marketplace.last_refresh}><small>Last refreshed {new Date(state().marketplace.last_refresh! * 1000).toLocaleString()}</small></Show></div><span class="row-buttons"><button class="button" disabled={state().busy} onClick={refresh}>{state().marketplace.exists ? "Reload marketplace" : "Load marketplace"}</button></span></section>
        <section class="setting-row"><div><h2>Updates</h2><p>Check marketplace versions manually.</p></div><button class="button" disabled={state().busy} onClick={() => mockMode() ? undefined : void run(() => api.checkUpdates())}>Check for updates</button></section>
        <section class="updates"><h2>Update all</h2><p>Running apps stop during updates and cannot be used until each update finishes.</p>
          <div class="update-table">
            <For each={state().apps.filter(a => a.installed)}>{a => <article class="update-app"><h3>{a.name}<Show when={a.preview}>{(preview) => <> <span class="preview-pill">preview ({preview()})</span></>}</Show></h3><div class="update-details"><span>Installed version <b title={a.version_app ?? undefined}>{shortVersion(a.version_app) ?? "unknown"}</b></span><span>Latest version <b>{shortVersion(resolvedUpstreamVersion(a)) ?? "unknown"}</b></span><span>Recipe <b>{a.version_installed ?? "not installed"}</b> → <b>{a.version_latest ?? "unknown"}</b></span><span>State <b>{a.phase}</b></span></div></article>}</For>
          </div>
          <Show when={!allConfirm()}><button class="button primary" disabled={state().busy || !state().apps.some(a => a.installed && a.update_available)} onClick={() => setAllConfirm(true)}>Update all</button></Show>
          <Show when={allConfirm()}><div class="confirm-strip"><span>Update every installed app now?</span><button class="button" onClick={() => setAllConfirm(false)}>Cancel</button><button class="button primary" disabled={state().busy} onClick={doUpdateAll}>Confirm</button></div></Show>
        </section>
        </Show>
        <Show when={settingsTab() === "Preview"}>
          <section class="preference-section"><h2>Developer mode</h2><p>Adds preview controls to every app: load one app's recipe from a branch or pull request, refresh it, or restore it to the default branch.</p>
            <label class="preference-toggle"><input type="checkbox" role="switch" checked={state().settings.developer_mode} onChange={e => setGlobalPref("developer_mode", e.currentTarget.checked)} /><span><b>Developer mode</b><small>Show the preview tab in the app settings and the preview actions on the app page. Remembered until you turn it off.</small></span></label>
            <Show when={!state().settings.developer_mode}><small class="preference-note">Preview controls are hidden while this is off.</small></Show>
          </section>
        </Show>
        <Show when={settingsTab() === "About"}>
          <section class="settings-about">
            <p class="settings-about-description">Autark is a portable launcher for managing and running your apps. Every app comes from a marketplace manifest or a local file you add, and installs into its own folder with its own tools.</p>
            <div class="autark-update">
              <div class="autark-update-copy">
                <h3>Autark updates</h3>
                <p class="settings-muted">{autarkUpdateText()}</p>
                <Show when={autarkUpdateError()}><p class="settings-muted autark-update-error">{autarkUpdateError()}</p></Show>
              </div>
              <div class="autark-update-actions">
                <button class="button" disabled={autarkUpdateBusy() || autarkUpdate()?.supported === false} onClick={() => void checkAutarkUpdate()}>{autarkUpdateBusy() ? "Checking..." : "Check for updates"}</button>
                <Show when={autarkUpdate()?.supported && autarkUpdate()?.available}><button class="button primary" disabled={autarkUpdateBusy()} onClick={() => setAutarkUpdateConfirm(true)}>Update Autark</button></Show>
              </div>
            </div>
            <Show when={autarkUpdateConfirm()}>
              <div class="confirm-strip"><span>Autark will stop running apps, replace its exe and restart. Continue?</span><button class="button" onClick={() => setAutarkUpdateConfirm(false)}>Cancel</button><button class="button primary" onClick={() => void installAutarkUpdate()}>Update and restart</button></div>
            </Show>
            <div class="settings-about-row"><span>Version</span><b>v{version()}</b></div>
            <div class="settings-about-row"><span>License</span><b>AGPL-3.0</b></div>
            <div class="settings-about-row"><span>Source</span><button onClick={() => openUrl("https://github.com/verzly/autark")}>github.com/verzly/autark</button></div>
            <div class="settings-about-row"><span>Marketplace</span><button onClick={() => openUrl("https://github.com/verzly/autark-marketplace")}>github.com/verzly/autark-marketplace</button></div>
          </section>
        </Show>
        </div>
        <footer class="about"><span>Autark <b>v{version()}{import.meta.env.DEV ? " (dev)" : ""}</b></span><span>AGPL-3.0</span><button onClick={() => openUrl("https://github.com/verzly/autark")}>Source</button><button onClick={() => openUrl("https://github.com/verzly/autark-marketplace")}>Marketplace</button></footer>
      </section></Show>
      <Show when={chooser()}><section class="marketplace-view" onKeyDown={chooserKeys}>
         <div class="marketplace-heading"><button class="back-button" onClick={hideChooser}>← back to homepage</button><div><span class="eyebrow">MARKETPLACE</span><h1>Add an app</h1></div><div class="marketplace-tools"><input ref={dialogInput} class="search" aria-label="Search marketplace apps" placeholder="Search apps..." value={search()} onInput={e => { setSearch(e.currentTarget.value); setSelected(0); }} /><Show when={marketFilter() === "marketplace"}><button class="button" disabled={state().busy || state().marketplace.refreshing} onClick={refresh}>{state().marketplace.refreshing ? "Refreshing..." : "Reload marketplace"}</button></Show><Show when={marketFilter() === "local" && state().settings.experimental_local_apps}><button class="button" disabled={busy()} onClick={addLocalApp}>Add local app</button></Show><Show when={state().marketplace.last_refresh && marketFilter() === "marketplace"}><small>Last refreshed {new Date(state().marketplace.last_refresh! * 1000).toLocaleString()}</small></Show></div></div>
          <div class="market-filters" role="group" aria-label="App source"><button class={`market-filter ${marketFilter() === "builtin" ? "active" : ""}`} aria-pressed={marketFilter() === "builtin"} onClick={() => setMarketFilter("builtin")}>Built-in</button><button class={`market-filter ${marketFilter() === "marketplace" ? "active" : ""}`} aria-pressed={marketFilter() === "marketplace"} onClick={() => setMarketFilter("marketplace")}>Marketplace</button><Show when={state().settings.experimental_local_apps}><button class={`market-filter ${marketFilter() === "local" ? "active" : ""}`} aria-pressed={marketFilter() === "local"} onClick={() => setMarketFilter("local")}>Local</button></Show><span class="channel-current" title={`Catalogue: ${channelLabel()}`}><span class="channel-name">{channelLabel()}</span><Show when={marketplaceChannel() !== "stable"}><span class="preview-pill">Preview</span></Show></span></div>

          <Show when={marketFilter() === "marketplace"}>
           <Show when={state().marketplace.exists} fallback={<div class="marketplace-load"><p>Marketplace has not been loaded.</p><button class="button primary" disabled={state().marketplace.refreshing} onClick={refresh}>Load marketplace</button></div>}>
             <Show when={!state().marketplace.refreshing} fallback={<div class="marketplace-load">Refreshing marketplace...</div>}>
               <Show when={marketplaceApps().length} fallback={<div class="marketplace-load">No apps match your search.</div>}>
                 <div class="marketplace-grid" role="list" aria-label="Marketplace apps"><For each={marketplaceApps()}>{(a, i) => {
                   const opened = () => openIds().includes(a.id);
                   return <article role="listitem" tabIndex={0} class={`market-card ${selected() === i() ? "market-selected" : ""}`} onClick={() => setDetailApp(a)} onKeyDown={e => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setDetailApp(a); } }} onMouseEnter={() => setSelected(i())}>
                      <div class="market-card-head"><span class="badge large" style={{ "--hue": hue(a.id) }}><Show when={a.icon_data} fallback={a.id[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><div><h2>{a.name}</h2><code>{a.id}</code></div></div>
                      <p class="market-description">{a.description}</p><div class="market-versions"><span>Installed <b title={a.version_app ?? undefined}>{shortVersion(a.version_app) ?? "not installed"}</b><Show when={a.preview}>{preview => <> <span class="preview-pill">preview ({preview()})</span></>}</Show></span><span>Latest <b title={a.local ? undefined : resolvedUpstreamVersion(a) ?? undefined}>{a.local ? "local" : shortVersion(resolvedUpstreamVersion(a)) ?? "unknown"}</b></span><Show when={!a.local}><span>Recipe <b title={a.version_latest ?? undefined}>{a.version_latest ?? "unknown"}</b></span></Show></div>
                     <div class="market-requirements"><Show when={a.requirements.disk_gb != null}><span>{a.requirements.disk_gb} GB disk</span></Show><Show when={a.requirements.webview2}><span>WebView2</span></Show></div>
                     <div class="market-links" onClick={e => e.stopPropagation()}><Show when={a.license}><span>{a.license}</span></Show><Show when={a.homepage}><button onClick={() => openUrl(a.homepage!)}>Homepage ↗</button></Show></div>
                      <Show when={a.installed} fallback={<div class="market-actions" onClick={e => e.stopPropagation()}><button class="button market-action icon-only" disabled={working(a.phase)} aria-label={`View ${a.name}`} title="View" onClick={() => openApp(a.id)}><Icon name="eye" /></button><button class="button primary market-action icon-only" disabled={working(a.phase)} aria-label={`Install ${a.name}`} title="Install" onClick={() => installMarketplaceApp(a)}><Icon name="plus" /></button></div>}>
                        <div class="market-actions" onClick={e => e.stopPropagation()}><Show when={a.settings_update_available && a.installed && !a.local && !a.preview}><button class="icon-button" disabled={busy() || working(a.phase) || a.running || dirty(a)} aria-label="Update settings schema" title="Update settings schema" onClick={() => updateSettingsSchema(a)}><Icon name="gear" /></button></Show><Show when={a.local}><button class="button market-view-action" disabled={busy()} onClick={() => replaceLocalApp(a)}>Edit</button></Show><Show when={!a.local && (a.update_available || upstreamNewer(a) || a.source_reinstall_required)}><button class={`icon-button ${a.update_available || upstreamNewer(a) ? "update-button" : ""}`} disabled={working(a.phase)} aria-label={a.source_reinstall_required && !(a.update_available || upstreamNewer(a)) ? `Reinstall ${a.name} to apply selected source` : `Update ${a.name}`} title={a.source_reinstall_required && !(a.update_available || upstreamNewer(a)) ? "Reinstall required to apply selected source" : "Update"} onClick={() => installMarketplaceApp(a)}><Icon name={a.source_reinstall_required && !(a.update_available || upstreamNewer(a)) ? "reload" : "download"} /></button></Show><button class={`button market-action icon-only ${opened() ? "opened-action" : "primary"}`} disabled={!opened() && working(a.phase)} aria-label={opened() ? `Show ${a.name}` : `Open ${a.name}`} title={opened() ? "Show window" : "Open"} onClick={() => opened() ? openApp(a.id) : activateMarketplaceApp(a)}><Icon name="eye" /></button></div>
                     </Show>
                   </article>;
                 }}</For></div>
               </Show>
             </Show>
           </Show>
         </Show>
          <Show when={marketFilter() === "local"}>
            <Show when={marketplaceApps().length} fallback={<div class="marketplace-load">No local apps yet.</div>}>
             <div class="marketplace-grid" role="list" aria-label="Local apps"><For each={marketplaceApps()}>{(a, i) => {
               const opened = () => openIds().includes(a.id);
               return <article role="listitem" tabIndex={0} class={`market-card ${selected() === i() ? "market-selected" : ""}`} onMouseEnter={() => setSelected(i())} onClick={() => setDetailApp(a)} onKeyDown={e => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setDetailApp(a); } }}>
                  <div class="market-card-head"><span class="badge large" style={{ "--hue": hue(a.id) }}><Show when={a.icon_data} fallback={a.id[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><div><h2>{a.name}</h2><code>{a.id}</code></div><span class="local-tag">local</span></div>
                  <p class="market-description">{a.description}</p><div class="market-versions"><span>Installed <b title={a.version_app ?? undefined}>{shortVersion(a.version_app) ?? "not installed"}</b></span><span>Latest <b>local</b></span></div>
                 <div class="market-links" onClick={e => e.stopPropagation()}><Show when={a.license}><span>{a.license}</span></Show><Show when={a.homepage}><button onClick={() => openUrl(a.homepage!)}>Homepage ↗</button></Show></div>
                 <div class="market-actions" onClick={e => e.stopPropagation()}><button class="button market-view-action" disabled={working(a.phase)} onClick={() => replaceLocalApp(a)}>Edit</button>
                   <Show when={a.installed} fallback={<button class="button primary market-action" disabled={working(a.phase)} onClick={() => installMarketplaceApp(a)}>Install</button>}>
                     <button class={`button market-action icon-only ${opened() ? "opened-action" : "primary"}`} disabled={!opened() && working(a.phase)} aria-label={opened() ? `Show ${a.name}` : `Open ${a.name}`} title={opened() ? "Show window" : "Open"} onClick={() => opened() ? openApp(a.id) : activateMarketplaceApp(a)}><Icon name="eye" /></button>
                   </Show>
                 </div>
               </article>;
             }}</For></div>
           </Show>
          </Show>
          <Show when={marketFilter() === "builtin"}>
            <section class="builtin-content">
              <Show when={builtinApps().length} fallback={<p class="marketplace-load">No built-in apps yet. Autark's own tools appear here.</p>}>
                <div class="marketplace-grid" role="list" aria-label="Built-in apps"><For each={builtinApps()}>{(entry, i) => {
                  const title = entry.name.replace(/\.exe$/i, "");
                  const isGit = entry.name.toLowerCase() === "git.exe";
                  const isPg0 = entry.name.toLowerCase() === "pg0.exe";
                  const isBin = entry.name.toLowerCase() === "bin.exe";
                  const binAvailable = state().mise.bin.some(item => item.name.toLowerCase() === "bin.exe");
                  const byBin = binAvailable && !isGit && !isPg0 && !isBin && entry.name.toLowerCase() !== "mise.exe";
                  const git = state().git;
                  const systemMise = isResolvedMise(entry.name);
                  const tag = isGit ? (git.installed ? "By Autark" : git.external?.from_mise ? "By mise" : git.external ? "By your machine" : "Not installed") : isPg0 ? (state().pg0.available && state().pg0.path?.startsWith(state().settings.root) ? "By Autark" : "Not installed") : isBin ? (binAvailable ? "By Autark" : "Not installed") : byBin ? "By bin" : systemMise ? "Not installed" : "By Autark";
                  const external = isGit ? git.external?.path ?? null : isPg0 ? state().pg0.source ?? state().pg0.path ?? null : entry.path || null;
                  return <article role="listitem" class={`market-card ${selected() === i() ? "market-selected" : ""}`} onMouseEnter={() => setSelected(i())}>
                    <div class="market-card-head"><span class="badge large" style={{ "--hue": hue(entry.name) }}><Show when={builtinLogo(entry.name)} fallback={title[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><div><h2>{title}</h2><code>{entry.name}</code></div><span class="local-tag">{tag}</span></div>
                    <p class="market-description">{isGit ? "Installed once by Autark's mise, next to the rest of its runtime." : isPg0 ? "Installed by Autark's mise. Apps share the payload only after you move it into Autark." : isBin ? "Installs any GitHub release into Autark's bin and updates the tools it manages." : byBin ? "Installed and updated by bin from its GitHub releases." : systemMise ? "Autark runs every app through this mise." : "Managed in Autark's own bin folder."}</p>
                    <Show when={isGit ? git.installed : isPg0 ? state().pg0.available : isBin ? binAvailable : byBin || !systemMise}><div class="market-versions"><span>Version <b>{entry.version ?? "unknown"}</b></span><span>By <b>{isGit ? "Autark" : isPg0 ? "Autark" : isBin ? "Autark" : byBin ? "bin" : state().mise.source}</b></span></div>
                      <div class="market-links"><span>{isGit ? git.path : isPg0 ? state().pg0.path ?? "not resolved" : entry.path || state().mise.bin_path}</span></div></Show>
                    <div class="market-actions">
                      <Show when={!systemMise}><button class="button market-action icon-only" aria-label={`Show ${title}`} title="Show" onClick={() => openBuiltin(entry.name)}><Icon name="eye" /></button></Show>
                      <Show when={entry.name.toLowerCase() === "mise.exe" && !systemMise}><button class="icon-button update-button static" disabled={busy()} aria-label={`Update ${title}`} title="Update" onClick={() => { openBuiltin(entry.name); void run(() => api.updateMise()); }}><Icon name="download" /></button></Show>
                      <Show when={isBin}><Show when={binAvailable} fallback={<button class="button primary market-action" disabled={busy()} title="Download bin into Autark's bin folder" onClick={() => { openBuiltin(entry.name); void run(() => api.installBin()); }}>Install</button>}><button class="icon-button update-button static" disabled={busy()} aria-label={`Update ${title}`} title="Run bin update for bin and the tools it manages" onClick={() => { openBuiltin(entry.name); void run(() => api.updateBin()); }}><Icon name="download" /></button></Show></Show>
                      <Show when={byBin}><button class="icon-button update-button static" disabled={busy()} aria-label={`Update ${title}`} title={`Run bin update ${title.toLowerCase()}`} onClick={() => { openBuiltin(entry.name); void run(() => api.updateBin(title)); }}><Icon name="download" /></button></Show>
                      <Show when={isGit}><Show when={git.installed} fallback={<button class="button primary market-action" disabled={busy() || !state().mise.available} onClick={() => { openBuiltin(entry.name); void run(() => api.installGit()); }}>Install</button>}><button class="icon-button update-button static" disabled={busy()} aria-label={`Update ${title}`} title="Update" onClick={() => { openBuiltin(entry.name); void run(() => api.updateGit()); }}><Icon name="download" /></button></Show></Show>
                      <Show when={isPg0}><Show when={state().pg0.available} fallback={<button class="button primary market-action" disabled={busy()} title="Install pg0 with Autark's mise" onClick={() => { openBuiltin(entry.name); void run(() => api.installPg0(false)); }}>Install</button>}><button class="icon-button update-button static" disabled={busy()} aria-label={`Update ${title}`} title="Install the latest pg0 with Autark's mise" onClick={() => { openBuiltin(entry.name); void run(() => api.installPg0(true)); }}><Icon name="download" /></button></Show></Show>
                      <Show when={isPg0 && state().pg0.available}>
                        <Show when={pg0RemoveConfirm()} fallback={<button class="icon-button danger-button" disabled={busy()} aria-label={`Uninstall ${title}`} title="Uninstall" onClick={() => setPg0RemoveConfirm(true)}><Icon name="trash" /></button>}>
                          <div class="confirm-strip"><span>Remove pg0 from Autark?</span><button class="button" onClick={() => setPg0RemoveConfirm(false)}>Cancel</button><button class="button" disabled={busy()} onClick={() => { setPg0RemoveConfirm(false); void run(() => api.uninstallPg0()); }}>Uninstall</button></div>
                        </Show>
                      </Show>
                      <Show when={!systemMise && !isGit && !isPg0 && !isBin}>
                        <Show when={binRemoveConfirm() !== entry.name}><button class="icon-button danger-button" aria-label={`Remove ${entry.name}`} title="Remove from Autark's bin folder" onClick={() => setBinRemoveConfirm(entry.name)}><Icon name="trash" /></button></Show>
                        <Show when={binRemoveConfirm() === entry.name}><div class="confirm-strip"><span>Remove {entry.name} from Autark's bin folder?</span><button class="button" onClick={() => setBinRemoveConfirm(null)}>Cancel</button><button class="button" disabled={busy()} onClick={() => { setBinRemoveConfirm(null); void run(() => api.removeBinEntry(entry.name)); }}>Remove</button></div></Show>
                      </Show>
                      <Show when={systemMise}><p class="market-unavailable">{external ? <>Autark currently uses the external mise at <button class="inline-link" onClick={() => revealFile(external)}>{external}</button></> : "No mise found on this machine."}</p></Show>
                      <Show when={isGit && !git.installed}><p class="market-unavailable">{external ? <>Autark currently uses the {git.external?.from_mise ? "git installed by mise" : "git"} at <button class="inline-link" onClick={() => revealFile(external)}>{external}</button></> : "No git found on this machine."}</p></Show>
                    </div>
                  </article>;
                }}</For></div>
              </Show>
            </section>
          </Show>
       </section></Show>
      <Show when={detailApp()}>{app => {
        const opened = () => openIds().includes(app().id);
        const close = () => setDetailApp(null);
        return (
        <div class="backdrop" tabIndex={-1} onKeyDown={e => { if (e.key === "Escape") close(); }} onClick={e => { if (e.target === e.currentTarget) close(); }}>
          <div class="dialog market-detail-dialog" role="dialog" aria-modal="true" aria-labelledby="market-detail-title">
            <div class="dialog-title">
              <div class="market-detail-heading">
                <span class="badge large" style={{ "--hue": hue(app().id) }}><Show when={app().icon_data} fallback={app().id[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span>
                <div><span class="eyebrow">APP DETAILS</span><h2 id="market-detail-title">{app().name}</h2><code>{app().id}</code></div>
              </div>
              <button class="icon-button" aria-label="Close app details" onClick={close}><Icon name="close" /></button>
            </div>
            <div class="market-detail-body">
              <p class="market-description-full">{app().description}</p>
              <div class="market-detail-grid">
                <section>
                  <h3>Versions</h3>
                  <dl class="market-detail-list">
                    <div><dt>Installed</dt><dd class="mono" title={app().version_app ?? undefined}>{app().version_app ?? "not installed"}</dd></div>
                    <div><dt>Latest</dt><dd class="mono" title={app().local ? undefined : resolvedUpstreamVersion(app()) ?? undefined}>{app().local ? "local" : resolvedUpstreamVersion(app()) ?? "unknown"}</dd></div>
                    <Show when={!app().local}><div><dt>Recipe</dt><dd class="mono">{app().version_latest ?? "unknown"}</dd></div></Show>
                    <Show when={app().preview}>{preview => <div><dt>Preview</dt><dd class="mono">{preview()}</dd></div>}</Show>
                  </dl>
                </section>
                <section>
                  <h3>Links</h3>
                  <dl class="market-detail-list">
                    <div><dt>License</dt><dd>{app().license ?? "unknown"}</dd></div>
                    <div><dt>Homepage</dt><dd>{app().homepage ? <button class="inline-link" onClick={() => openUrl(app().homepage!)}>{app().homepage}</button> : "unknown"}</dd></div>
                  </dl>
                </section>
              </div>
              <Show when={app().requirements.disk_gb != null || app().requirements.webview2}>
                <div class="market-detail-requirements">
                  <Show when={app().requirements.disk_gb != null}><span>{app().requirements.disk_gb} GB disk</span></Show>
                  <Show when={app().requirements.webview2}><span>WebView2</span></Show>
                </div>
              </Show>
              <Show when={app().source_releases && !app().local}><section class="preference-section">
                <h3>Source version</h3>
                <p>Choose which published release to install. Latest release is used by default.</p>
                <SourceReleasePicker app={app()} selected={app().prefs.source_ref} disabled={busy() || working(app().phase)} onSelect={ref => void saveSourceRef(app(), ref)} />
                <label class="field"><span>Git ref (tag, branch, or commit)</span><div class="field-control source-ref-control"><input class="search" aria-label="Git ref (tag, branch, or commit)" value={sourceRefValue(app())} disabled={busy() || working(app().phase)} onInput={e => setSourceRefDrafts(d => ({ ...d, [app().id]: e.currentTarget.value }))} /><button class="button" disabled={busy() || working(app().phase)} onClick={() => void saveSourceRef(app(), sourceRefValue(app()))}>Apply</button></div></label>
              </section></Show>
              <div class="market-detail-actions">
                 <Show when={app().installed} fallback={<><button class="button market-view-action" disabled={busy() || working(app().phase)} onClick={() => { close(); openApp(app().id); }}><Icon name="eye" /> View</button><button class="button primary" disabled={busy() || working(app().phase)} onClick={() => { close(); installMarketplaceApp(app()); }}><Icon name="plus" /> Install</button></>}>
                  <Show when={app().local}><button class="button market-view-action" disabled={busy()} onClick={() => { close(); replaceLocalApp(app()); }}>Edit</button></Show>
                  <Show when={app().settings_update_available && !app().local && !app().preview}><button class="button" disabled={state().busy || working(app().phase) || app().running || dirty(app())} onClick={() => updateSettingsSchema(app())}><Icon name="gear" /> Update settings schema</button></Show>
                   <Show when={!app().local && (app().update_available || upstreamNewer(app()) || app().source_reinstall_required || app().source_releases)}><button class={`button ${app().update_available || upstreamNewer(app()) ? "primary" : ""}`} disabled={busy() || working(app().phase)} onClick={() => { close(); installMarketplaceApp(app()); }}><Icon name={app().source_reinstall_required && !(app().update_available || upstreamNewer(app())) ? "reload" : "download"} /> {app().source_reinstall_required && !(app().update_available || upstreamNewer(app())) ? "Reinstall" : "Update"}</button></Show>
                   <button class="button primary" disabled={busy() || (!opened() && working(app().phase))} onClick={() => { close(); opened() ? openApp(app().id) : activateMarketplaceApp(app()); }}><Icon name="eye" /> {opened() ? "Show" : "Open"}</button>
                </Show>
              </div>
            </div>
          </div>
        </div>
        );
      }}</Show>
      <Show when={!chooser() && !settingsOpen() && isBuiltin(active())}>
          <Show when={builtinSettings()}>
          <AppSettingsPage name={() => builtinName(active())} targetId={() => active() ?? ""} backLabel={() => `← back to ${builtinName(active())} app`} onBack={() => setBuiltinSettings(false)} tabs={() => ["General"]} currentTab={builtinSettingsTab} onTab={setBuiltinSettingsTab} tabLabel={tab => tab} fields={() => []}
            reinstall={{ description: "Reinstall this tool for Autark.", applicable: () => ["git.exe", "pg0.exe", "mise.exe"].includes(active()?.toLowerCase() ?? "") && builtinInstalled(active()), disabled: () => busy(), onConfirm: () => { const id = active()?.toLowerCase(); setBuiltinSettings(false); if (id === "pg0.exe") { openBuiltin("pg0.exe"); void run(() => api.installPg0(true)); } else if (id === "git.exe") { void run(() => api.updateGit()); } else { void run(() => api.updateMise()); } } }}
            uninstall={{ description: "", applicable: () => builtinInstalled(active()), unavailableReason: () => active()?.toLowerCase() === "git.exe" ? "Autark needs git for marketplace updates." : active()?.toLowerCase() === "bin.exe" ? "Autark needs bin to install marketplace app tools." : active()?.toLowerCase() === "pg0.exe" && state().pg0.used_by.length > 0 ? `Uninstall these apps before removing pg0: ${state().pg0.used_by.join(", ")}.` : undefined, disabled: () => busy() || active()?.toLowerCase() === "git.exe" || active()?.toLowerCase() === "bin.exe" || active()?.toLowerCase() === "mise.exe" && !localInstalled() || active()?.toLowerCase() === "pg0.exe" && state().pg0.used_by.length > 0, onConfirm: () => { const id = active(); if (!id) return; setBuiltinSettings(false); void run(() => id.toLowerCase() === "pg0.exe" ? api.uninstallPg0() : api.removeBinEntry(id)); } }} />
        </Show>
        <Show when={!builtinSettings()}>
          <AppMainPage id={() => active() ?? ""} name={() => builtinName(active())}
            badge={{ src: () => builtinLogo(active() ?? ""), fallback: () => builtinName(active())[0]?.toUpperCase() ?? "", hue: () => hue(active() ?? "") }}
            version={{ type: "builtin", version: () => builtinVersion(active()), ownership: () => builtinOwnership(active()) }}
            backLabel="Back to built-in apps" onBack={() => { setMarketFilter("builtin"); showChooser(); }} settingsLabel="Settings" onSettings={() => { setBuiltinSettingsTab("General"); setBuiltinSettings(true); }}
            actions={() => {
              const id = active()?.toLowerCase();
              return [
                { id: "mise-update", label: () => "Update", className: () => "primary", visible: () => id === "mise.exe" && localInstalled(), disabled: busy, onClick: () => void run(() => api.updateMise()) },
                { id: "mise-change", label: () => "Change mise.exe", className: () => "", visible: () => id === "mise.exe", disabled: () => false, onClick: () => setMiseScreen(true) },
                { id: "mise-remove", label: () => "Remove", className: () => "danger", visible: () => id === "mise.exe" && localInstalled(), disabled: busy, onClick: () => void run(() => api.removeBinEntry("mise.exe")) },
                { id: "git-install", label: () => "Install", className: () => "primary", visible: () => id === "git.exe" && !state().git.installed, disabled: busy, onClick: () => void run(() => api.installGit()) },
                { id: "git-update", label: () => "Update", className: () => "primary", visible: () => id === "git.exe" && state().git.installed, disabled: busy, onClick: () => void run(() => api.updateGit()) },
                { id: "pg0-install", label: () => "Install", className: () => "primary", visible: () => id === "pg0.exe" && !state().pg0.available, disabled: busy, onClick: () => void run(() => api.installPg0(false)) },
                { id: "pg0-update", label: () => "Update", className: () => "primary", visible: () => id === "pg0.exe" && state().pg0.available, disabled: busy, onClick: () => void run(() => api.installPg0(true)) },
                { id: "bin-install", label: () => "Install", className: () => "primary", visible: () => id === "bin.exe" && !state().mise.bin.some(entry => entry.name.toLowerCase() === "bin.exe"), disabled: busy, onClick: () => void run(() => api.installBin()) },
                { id: "bin-update", label: () => "Update", className: () => "primary", visible: () => id === "bin.exe" && state().mise.bin.some(entry => entry.name.toLowerCase() === "bin.exe"), disabled: busy, onClick: () => void run(() => api.updateBin()) },
                { id: "bin-managed-update", label: () => "Update with bin", className: () => "primary", visible: () => !!id && !["mise.exe", "git.exe", "pg0.exe", "bin.exe"].includes(id) && state().mise.bin.some(entry => entry.name.toLowerCase() === "bin.exe"), disabled: busy, onClick: () => void run(() => api.updateBin((active() ?? "").replace(/\.exe$/i, ""))) },
              ];
            }}
            faq={() => []} terminal={() => terminalHandles()[active() ?? ""]} onTerminalSlot={registerTerminalSlot} metadata={{ type: "builtin", path: () => active()?.toLowerCase() === "git.exe" ? state().git.path ?? "not resolved" : active()?.toLowerCase() === "pg0.exe" ? state().pg0.path ?? "not resolved" : binEntry(active() ?? "")?.path || state().mise.path || state().mise.bin_path, name: () => builtinName(active()) }} />
        </Show>
      </Show>
      <Show when={!chooser() && !settingsOpen() && active() === AUTARK_TAB}><section class="empty-state"><div class="empty-mark">autark</div>
        <div class="landing-app-list" role="list" aria-label="Installed apps">
          <Show when={state().apps.some(a => a.installed)} fallback={<p class="landing-empty" role="listitem">No apps are installed yet.</p>}>
            <For each={state().apps.filter(a => a.installed)}>{a => <button class="landing-app-row" role="listitem" onClick={() => openApp(a.id)}>
              <span class="badge" style={{ "--hue": hue(a.id) }}><Show when={a.icon_data} fallback={a.id[0]?.toUpperCase()}>{src => <img src={src()} alt="" />}</Show></span><span>{a.name}</span><Show when={a.installed}><small>Installed</small></Show>
            </button>}</For>
          </Show>
          <button class="landing-app-row landing-marketplace-action" role="listitem" onClick={showChooser}>Go to marketplace</button>
        </div>
      </section></Show>
      <Show when={!chooser() && !settingsOpen() && currentApp()}>{app => {
        const a = () => app();
        const p = () => a().phase;
        const busyApp = () => appBusy(a());
        const elapsed = () => a().elapsed_secs ?? (a().started_at ? Math.max(0, clock() - a().started_at!) : null);
        const canStart = () => !busyApp() && a().installed && a().can_start && p() === "installed";
        const canStop = () => a().can_start && p() !== "stopping" && (p() === "running" || p() === "starting" || a().running);
        const confirmInstall = () => { setPanel(null); action(a().installed ? "update" : "install", a()); };
        const pageActions = (): AppMainAction[] => [
          { id: "install", label: () => a().installed ? (a().source_reinstall_required ? "Reinstall" : "Update") : "Install", className: () => `primary ${a().installed && (a().update_available || upstreamNewer(a())) ? "update-ready" : ""}`, visible: () => !a().local, disabled: busyApp, onClick: () => setPanel("install"), title: () => a().source_reinstall_required ? "Reinstall required to apply selected source" : a().installed ? "Update" : "Install" },
          { id: "settings-schema", label: () => "Update settings schema", icon: "gear", className: () => "", visible: () => a().settings_update_available && !a().local && !a().preview, disabled: () => busyApp() || state().busy || a().running || dirty(a()), onClick: () => updateSettingsSchema(a()) },
          { id: "start", label: () => "Start", className: () => "", visible: () => a().can_start, disabled: () => !canStart(), onClick: () => action("start", a()) },
          { id: "stop", label: () => "Stop", className: () => "", visible: () => a().can_start, disabled: () => !canStop(), onClick: () => action("stop", a()) },
          { id: "open", label: () => "Open", className: () => "", visible: () => true, disabled: () => busyApp() || !a().url, onClick: () => action("open", a()) },
          ...a().actions.map(item => ({ id: item.id, label: () => item.label, className: () => "", visible: () => true, disabled: () => busyApp() || !a().installed, secondary: true, onClick: () => item.confirm ? setPanel(`action:${item.id}`) : void run(() => api.runAction(a().id, item.id)) })),
          { id: "cancel", label: () => "Cancel operation", className: () => "", visible: () => working(p()), disabled: () => false, onClick: () => action("cancel", a()) },
        ];
        return <Show when={appSettingsOpen() === a().id} fallback={<AppMainPage id={() => a().id} terminal={() => terminalHandles()[a().id]} onTerminalSlot={registerTerminalSlot} name={() => a().name}
          badge={{ src: () => a().icon_data, fallback: () => a().id[0]?.toUpperCase() ?? "", hue: () => hue(a().id) }}
          version={{ type: "marketplace", appVersion: () => a().version_app, local: () => a().local, recipeVersion: () => a().version_installed, updateAvailable: () => a().update_available, latestRecipeVersion: () => a().version_latest, newerUpstream: () => upstreamNewer(a()), upstreamVersion: () => resolvedUpstreamVersion(a()), preview: () => a().preview }}
          links={{ homepage: () => a().homepage, license: () => a().license, preview: { visible: () => !!a().preview && a().installed && !a().local, branch: () => a().preview ?? "", disabled: busyApp, appName: () => a().name, onRestore: () => setPanel("restore"), onRefresh: () => reloadAppSource(a()) } }}
          status={{ phase: p, step: () => a().step, elapsed }}
          backLabel="Back" onBack={() => { setActive(null); setChooser(false); }} settingsLabel={`${a().name} settings`} onSettings={() => { setPanel(null); setAppSettingsTab("General"); setAppSettingsOpen(a().id); }}
          actions={pageActions}
          collapse={() => state().settings.collapse_actions}
          panels={<><Show when={panel() === "install"}><div class="inline-panel"><p>Setup may install system components through mise and requires network access.</p><div><button class="button" onClick={() => setPanel(null)}>Cancel</button><button class="button primary" disabled={busyApp()} onClick={confirmInstall}>Confirm</button></div></div></Show><Show when={panel() === "restore"}><div class="inline-panel"><p>Reinstall this app from the marketplace's default branch? The preview build is replaced. Settings and user data are preserved.</p><div><button class="button" onClick={() => setPanel(null)}>Cancel</button><button class="button primary" disabled={busyApp()} onClick={() => { setPanel(null); restoreApp(a()); }}>Restore</button></div></div></Show><For each={a().actions.filter(item => item.confirm && panel() === `action:${item.id}`)}>{item => <div class="inline-panel"><p>Run {item.label}?</p><div><button class="button" onClick={() => setPanel(null)}>Cancel</button><button class="button primary" disabled={busyApp() || !a().installed} onClick={() => { setPanel(null); void run(() => api.runAction(a().id, item.id)); }}>Confirm</button></div></div>}</For></>}
           faq={() => a().faq}
          metadata={{ type: "marketplace", root: () => state().settings.root, id: () => a().id, appVersion: () => a().version_app, updateAvailable: () => false, latestVersion: () => a().version_latest, upstreamVersion: () => resolvedUpstreamVersion(a()), local: () => a().local, recipeVersion: () => a().version_installed, revealPath: () => reveal("app", a().id), checkUpdates: () => void run(() => api.checkUpdates()) }} />}>
          <AppSettingsPage name={() => a().name} targetId={() => a().id} backLabel={() => "← back to app"} onBack={() => { if (dirty(a()) && !confirm("Unsaved settings changes will be lost. Leave without saving?")) return; setAppSettingsOpen(null); }} tabs={() => appTabs(a())} currentTab={() => currentTab(a())} onTab={tab => setAppSettingsTab(tab)} tabLabel={tabLabel} save={{ visible: () => dirty(a()), disabled: busyApp, onSave: () => saveDraft(a()) }}
            beforeFields={<>
              <Show when={a().settings_schema.some(field => field.key === "pg0_installation_dir")}><section class="preference-section"><h2>pg0 binaries</h2><p class="settings-muted">PostgreSQL payload: {String(a().settings.pg0_installation_dir ?? "unknown")}. The databases stay in this app's folder either way.</p><div class="row-buttons"><button class="button" disabled={busyApp() || dirty(a())} onClick={() => migratePg0(a(), true)}>Move to Autark</button><button class="button" disabled={busyApp() || dirty(a())} onClick={() => migratePg0(a(), false)}>Move into the app</button></div></section></Show>
              <Show when={!a().local && a().source_branch !== null}><section class="preference-section">
                 <h2>Source version</h2>
                  <p>Effective ref: <code>{a().source_ref ?? (a().source_releases ? "Latest release (resolved on install or update)" : a().source_branch ?? "not available")}</code></p>
                 <Show when={a().latest_upstream}>{latest => <p>Latest app release: <code>{latest()}</code></p>}</Show>
                 <Show when={a().source_releases}><p>Latest release is used by default.</p></Show>
                 <SourceReleasePicker app={a()} selected={a().prefs.source_ref} disabled={busy() || busyApp()} onSelect={ref => void saveSourceRef(a(), ref)} />
                <label class="field"><span>Git ref (tag, branch, or commit)</span><div class="field-control source-ref-control"><input class="search" aria-label="Git ref (tag, branch, or commit)" value={sourceRefValue(a())} disabled={busy() || busyApp()} onInput={e => setSourceRefDrafts(d => ({ ...d, [a().id]: e.currentTarget.value }))} /><button class="button" disabled={busy() || busyApp()} onClick={() => void saveSourceRef(a(), sourceRefValue(a()))}>Apply</button></div></label>
                 <p class="settings-muted">The marketplace app version is display metadata. Use a branch, tag, or commit that exists in the source repository.</p>
                <Show when={a().source_reinstall_required}><p class="settings-muted">Reinstall is required to apply {a().source_ref ?? "the selected source"}.</p></Show>
              </section></Show>
            </>}
            fields={() => currentTab(a()) === PREVIEW_TAB ? [] : tabFields(a(), currentTab(a()))}
            renderField={field => <SettingField app={a()} field={field} value={draftValue(a(), field.key)} settings={drafts()[a().id] ?? a().settings} lock={a().settings_locked.find(lock => lock.key === field.key)} setValue={value => setDraftValue(a(), field.key, value)} choose={() => void chooseFolder(a(), field)} />}
            alternate={{ when: () => currentTab(a()) === PREVIEW_TAB, content: <section class="preference-section"><h2>Preview source</h2><Show when={state().settings.developer_mode} fallback={<><p class="settings-muted">Developer mode is off. Preview sources are hidden.</p><button class="button" onClick={() => { setAppSettingsOpen(null); setSettingsReturn(a().id); setSettingsOpen(true); setSettingsTab("Preview"); }}>Open settings</button></>}><p class="settings-muted">Load only this app's recipe from a branch or pull request. Every other app stays on the default branch. Leave empty for the default branch.</p><div class="field-control"><input class="search" aria-label="Branch or pull request for this app" placeholder="Default branch" value={sourceValue(a())} disabled={busyApp()} onInput={e => setSourceValue(a(), e.currentTarget.value)} /><button class="button" disabled={busyApp()} onClick={() => void applyAppSource(a())}>Apply</button><button class="icon-button" disabled={busyApp() || !a().preview} aria-label={`Refresh ${a().name} from its preview source`} title="Refresh the recipe from the current source" onClick={() => reloadAppSource(a())}><Icon name="reload" /></button></div><p class="settings-muted">Current source: {a().preview ? <span class="preview-pill">preview ({a().preview})</span> : "default branch"}</p><Show when={a().preview}><Show when={panel() !== "restore"}><button class="button" disabled={busyApp()} onClick={() => setPanel("restore")}>Restore to stable</button></Show><Show when={panel() === "restore"}><div class="inline-panel"><p>Reinstall this app from the marketplace's default branch? The preview build is replaced. Settings and user data are preserved.</p><div><button class="button" onClick={() => setPanel(null)}>Cancel</button><button class="button primary" disabled={busyApp()} onClick={() => { setPanel(null); restoreApp(a()); }}>Restore</button></div></div></Show></Show></Show><footer class="metadata"><button title={state().settings.root + "\\apps\\" + a().id} onClick={() => reveal("app", a().id)}>{`${state().settings.root}\\apps\\${a().id}`}</button><span>{a().version_app ? <>app <span title={a().version_app ?? undefined}>{shortVersion(a().version_app)}</span></> : "app version unknown"}</span><code>{a().id}</code></footer></section> }}
            preferences={{ shortcut: { description: "A desktop shortcut that opens this app in Autark.", disabled: () => !a().installed, busy: () => busyApp() || shortcutBusy().includes(a().id), created: () => shortcutDone().includes(a().id), onCreate: () => { if (shortcutBusy().includes(a().id)) return; if (mockMode()) { setShortcutDone(ids => [...ids, a().id]); return; } setShortcutBusy(ids => [...ids, a().id]); void run(async () => { try { const next = await api.createShortcut(a().id); setShortcutDone(ids => ids.includes(a().id) ? ids : [...ids, a().id]); return next; } finally { setShortcutBusy(ids => ids.filter(x => x !== a().id)); } }); }, autostart: () => a().prefs.shortcut_autostart, setAutostart: value => setAppPref(a(), "shortcut_autostart", value), background: () => a().prefs.shortcut_background, setBackground: value => setAppPref(a(), "shortcut_background", value) }, startup: { checked: () => a().prefs.auto_start, onChange: value => setAppPref(a(), "auto_start", value) } }}
            reinstall={{ description: "Runs the full setup again with the current recipe. Settings and user data are preserved.", applicable: () => a().installed, disabled: () => busyApp() || !a().installed, onConfirm: () => { setPanel(null); action("reinstall", a()); } }}
            uninstall={{ description: "Remove this app from the launcher. User data and settings are preserved.", applicable: () => a().installed, disabled: () => busyApp() || !a().installed, onConfirm: () => { setPanel(null); action("remove", a()); } }} />
        </Show>;
      }}</Show>
      </>}>
      <section class="mise-onboarding">{pane()}</section>
      </Show>
      <Show when={miseInstalling() || misePicking() || resetting()}>
        <div class="mise-loading" role="status" aria-live="polite">
          <div class="empty-mark" aria-hidden="true">autark</div>
          <small class="mise-progress">{resetting() ? "Resetting Autark" : miseInstalling() ? "Installing Autark's mise" : `Using ${misePickTarget() ?? "the selected mise.exe"}`}</small>
          <div class="mise-bar" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={loadingPercent()}><span style={{ width: `${loadingPercent()}%` }} /></div>
          <small class="settings-muted">{loadingPercent()}%</small>
        </div>
      </Show>
    </main>
    <For each={terminalIds()}>{id => <AppTerminal
      id={id}
      listenersReady={terminalListenersReady}
      active={() => terminalIsActive(id)}
      slot={() => terminalSlots()[id]}
      registerSession={registerTerminalSession}
      onReady={setTerminalHandle}
      onHeader={lines => terminalHeaders.set(id, lines)}
      onError={setRequestError}
      onFailure={failTerminal}
    />}</For>
      <Show when={requestError() || currentApp()?.last_error || state().marketplace.error}>
      <div class="toasts">
        <Show when={requestError()}><div class="toast error-banner" role="alert">{sentence(requestError())}</div></Show>
        <Show when={terminalNotice()}><div class="toast notice-banner" role="status">{terminalNotice()}</div></Show>
        <Show when={currentApp()?.last_error}>{err => <div class="toast error-banner" role="alert">{sentence(err().message)}</div>}</Show>
        <Show when={state().marketplace.error}>{err => <div class="toast error-banner" role="alert">{sentence(err().message)}</div>}</Show>
      </div>
    </Show>
  </div>;
}

function SourceReleasePicker(props: { app: AppState; selected: string | null; disabled: boolean; onSelect: (ref: string | null) => void }) {
  const [open, setOpen] = createSignal(false);
  const [releases, setReleases] = createSignal<AppRelease[]>([]);
  const [page, setPage] = createSignal(0);
  const [hasMore, setHasMore] = createSignal(true);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal("");
  const [menuStyle, setMenuStyle] = createSignal<JSX.CSSProperties>({});
  let root: HTMLDivElement | undefined;
  let trigger: HTMLButtonElement | undefined;
  let menu: HTMLDivElement | undefined;
  let loadButton: HTMLButtonElement | undefined;
  let menuGeneration = 0;
  const load = async (fromControl = false) => {
    if (!props.app.source_releases || loading() || !hasMore()) return;
    const generation = menuGeneration;
    const restoreFocus = fromControl && document.activeElement === loadButton;
    let focusValue: string | null = null;
    let focusRetry = false;
    setLoading(true);
    setError("");
    try {
      const next = page() + 1;
      const result = mockMode()
        ? { releases: [{ tag: "v1.2.0", name: "v1.2.0", prerelease: false }, { tag: "v1.1.0", name: "v1.1.0", prerelease: false }], has_more: false }
        : await api.appReleases(props.app.id, next);
      const loaded = new Set(releaseRefs());
      const firstAdded = result.releases.find(release => !loaded.has(`refs/tags/${release.tag}`));
      focusValue = firstAdded ? `refs/tags/${firstAdded.tag}` : null;
      setReleases(items => {
        const seen = new Set(items.map(release => release.tag));
        return [...items, ...result.releases.filter(release => {
          if (seen.has(release.tag)) return false;
          seen.add(release.tag);
          return true;
        })];
      });
      setPage(next);
      setHasMore(result.has_more);
    } catch (e) { setError(errText(e)); focusRetry = true; }
    finally {
      setLoading(false);
      if (restoreFocus) requestAnimationFrame(() => {
        if (!open() || generation !== menuGeneration) return;
        const active = document.activeElement;
        if (active !== loadButton && active !== document.body && active !== document.documentElement) return;
        if (focusRetry && loadButton && menu?.contains(loadButton)) loadButton.focus();
        else if (focusValue) [...(menu?.querySelectorAll<HTMLButtonElement>("[data-source-option]") ?? [])].find(option => option.dataset.sourceValue === focusValue)?.focus();
        else focusChoice(choices().length - 1);
      });
    }
  };
  const releaseRefs = () => releases().map(release => `refs/tags/${release.tag}`);
  const customRef = () => props.selected && props.selected !== props.app.source_branch && !releaseRefs().includes(props.selected) ? props.selected : null;
  const choices = () => [
    "",
    ...(props.app.source_branch ? [props.app.source_branch] : []),
    ...releaseRefs(),
    ...(customRef() ? [customRef()!] : []),
  ];
  const choiceLabel = (value: string) => {
    if (!value) return props.app.source_releases ? "Latest release" : `Default branch${props.app.source_branch ? ` (${props.app.source_branch})` : ""}`;
    if (value === props.app.source_branch) return `Recipe branch: ${value}`;
    const release = releases().find(item => `refs/tags/${item.tag}` === value);
    return release
      ? `${release.tag}${release.name && release.name !== release.tag ? ` — ${release.name}` : ""}${release.prerelease ? " (pre-release)" : ""}`
      : `Custom ref: ${value}`;
  };
  const selectedIndex = () => Math.max(0, choices().findIndex(value => value === (props.selected ?? "")));
  const focusChoice = (index = selectedIndex()) => {
    const options = menu?.querySelectorAll<HTMLButtonElement>("[data-source-option]");
    if (options?.length) options[Math.max(0, Math.min(index, options.length - 1))]?.focus();
  };
  const updatePosition = () => {
    const rect = trigger?.getBoundingClientRect();
    if (!rect) return;
    const margin = 12;
    const gap = 4;
    const { clientWidth, clientHeight } = document.documentElement;
    const surface = trigger?.closest(".market-detail-dialog, main.card")?.getBoundingClientRect();
    const leftBound = Math.max(margin, (surface?.left ?? 0) + margin);
    const rightBound = Math.min(clientWidth - margin, (surface?.right ?? clientWidth) - margin);
    const left = Math.max(leftBound, Math.min(rect.left, rightBound));
    const right = rightBound;
    const top = Math.max(36 + margin, (surface?.top ?? 36) + margin);
    const bottom = Math.min(clientHeight - margin, (surface?.bottom ?? clientHeight) - margin);
    const clamp = (value: number, min: number, max: number) => Math.max(min, Math.min(value, max));
    const width = Math.max(0, right - left);
    const belowTop = clamp(rect.bottom + gap, top, bottom);
    const aboveBottom = clamp(rect.top - gap, top, bottom);
    const below = bottom - belowTop;
    const above = aboveBottom - top;
    const openAbove = below < above;
    const height = Math.max(0, openAbove ? above : below);
    if (width <= 0 || height < 16 || (surface && (rect.bottom <= surface.top || rect.top >= surface.bottom))) {
      closeMenu();
      return;
    }
    setMenuStyle({
      position: "fixed",
      left: `${clamp(rect.left, leftBound, rightBound)}px`,
      width: "max-content",
      "min-width": `${Math.min(rect.width, width)}px`,
      "max-width": `${width}px`,
      "max-height": `${height}px`,
      ...(openAbove ? { bottom: `${clientHeight - aboveBottom}px` } : { top: `${belowTop}px` }),
    });
  };
  const openMenu = (focus = false, focusIndex = selectedIndex()) => {
    if (props.disabled) return;
    if (!open()) menuGeneration++;
    setOpen(true);
    updatePosition();
    if (props.app.source_releases && page() === 0) void load();
    if (focus) requestAnimationFrame(() => { if (open()) focusChoice(focusIndex); });
  };
  const closeMenu = (restoreFocus = false) => {
    if (open()) menuGeneration++;
    setOpen(false);
    if (restoreFocus) trigger?.focus();
  };
  const onTriggerKeyDown = (event: KeyboardEvent) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      openMenu(true, selectedIndex());
    } else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      open() ? closeMenu() : openMenu(true, selectedIndex());
    } else if (event.key === "Escape" && open()) {
      event.preventDefault();
      closeMenu(true);
    }
  };
  const onMenuKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault();
      closeMenu(true);
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const options = [...(menu?.querySelectorAll<HTMLButtonElement>("[data-source-option]") ?? [])];
    const current = options.indexOf(document.activeElement as HTMLButtonElement);
    const loadControl = menu?.querySelector<HTMLButtonElement>("[data-source-load]");
    if (event.key === "End" && loadControl) {
      loadControl.focus();
      return;
    }
    if (event.key === "ArrowDown" && current === options.length - 1 && loadControl) {
      loadControl.focus();
      return;
    }
    if (event.key === "ArrowUp" && document.activeElement === loadControl) {
      focusChoice(options.length - 1);
      return;
    }
    const from = current < 0 ? selectedIndex() : current;
    const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1 : from + (event.key === "ArrowDown" ? 1 : -1);
    focusChoice(next);
  };
  onMount(() => {
    const outside = (event: PointerEvent) => {
      if (open() && !root?.contains(event.target as Node)) closeMenu();
    };
    const reposition = () => { if (open()) updatePosition(); };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("scroll", reposition, true);
    window.addEventListener("resize", reposition);
    onCleanup(() => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("scroll", reposition, true);
      window.removeEventListener("resize", reposition);
    });
  });
  return <>
    <div class="source-picker" ref={root}>
      <div class="field">
        <span>Selected source</span>
        <button ref={trigger} class="button source-picker-trigger" type="button" aria-haspopup="listbox" aria-expanded={open()} disabled={props.disabled} onClick={() => open() ? closeMenu() : openMenu()} onKeyDown={onTriggerKeyDown}>
          <span>{choiceLabel(props.selected ?? "")}</span><span class="source-picker-chevron" aria-hidden="true" />
        </button>
      </div>
      <Show when={open()}>
        <div ref={menu} class="source-picker-menu" style={menuStyle()} onKeyDown={onMenuKeyDown} onFocusOut={() => requestAnimationFrame(() => { if (open() && !root?.contains(document.activeElement)) closeMenu(); })}>
          <div class="source-picker-options" role="listbox" aria-label="Source versions">
            <For each={choices()}>{value => <button type="button" class="source-picker-option" role="option" data-source-option data-source-value={value} tabIndex={-1} aria-selected={props.selected === value || props.selected === null && value === ""} onClick={() => { props.onSelect(value || null); closeMenu(true); }}>{choiceLabel(value)}</button>}</For>
          </div>
          <Show when={props.app.source_releases}>
            <Show when={loading()}><div class="source-picker-status" role="status">Loading releases…</div></Show>
            <Show when={error()}>{message => <div class="source-picker-error" role="alert">{message()}</div>}</Show>
            <Show when={!loading() && !error() && page() > 0 && releases().length === 0}><div class="source-picker-status">No published releases found.</div></Show>
            <Show when={hasMore()}><button ref={loadButton} type="button" class="source-picker-more" data-source-load aria-disabled={loading()} onClick={() => void load(true)}>{loading() ? "Loading releases…" : error() ? "Retry" : page() === 0 ? "Load releases" : "Load more releases"}</button></Show>
            <Show when={!loading() && !error() && page() > 0 && !hasMore()}><div class="source-picker-status">All releases loaded</div></Show>
          </Show>
        </div>
      </Show>
    </div>
  </>;
}

type FolderEntry = { path: string; distros: string[] };

function FolderListField(props: { field: AppSetting; value: unknown; disabled: boolean; setValue: (v: unknown) => void }) {
  const [distros, setDistros] = createSignal<string[]>([]);
  const [failed, setFailed] = createSignal(false);
  onMount(() => {
    if (mockMode()) { setDistros(["Ubuntu", "Debian"]); return; }
    void api.wslDistros().then(setDistros).catch(() => setFailed(true));
  });
  const entries = (): FolderEntry[] => Array.isArray(props.value) ? props.value as FolderEntry[] : [];
  const write = (next: FolderEntry[]) => props.setValue(next);
  const add = async () => {
    let picked: string | null = null;
    try { picked = mockMode() ? `C:\\dev\\project-${entries().length + 1}` : await api.pickDirectory("folder"); }
    catch { setFailed(true); return; }
    if (!picked || entries().some(entry => entry.path.toLowerCase() === picked!.toLowerCase())) return;
    write([...entries(), { path: picked, distros: [] }]);
  };
  const toggle = (index: number, name: string) => write(entries().map((entry, i) => {
    if (i !== index) return entry;
    const currently = name === "all" ? ["all"] : entry.distros.filter(distro => distro !== "all");
    const next = name === "all" ? ["all"] : currently.includes(name) ? currently.filter(distro => distro !== name) : [...currently, name];
    return { ...entry, distros: next };
  }));
  return <label class="field"><span>{props.field.label}</span>
    <div class="folder-list">
      <For each={entries()}>{(entry, i) => <div class="folder-row">
        <div class="folder-row-head"><code>{entry.path}</code><button class="button" disabled={props.disabled} onClick={() => write(entries().filter((_, j) => j !== i()))}>Remove</button></div>
        <div class="folder-distros">
          <button class="button" aria-pressed={entry.distros.includes("all")} disabled={props.disabled} onClick={() => toggle(i(), "all")}>All</button>
          <For each={distros()}>{name => <button class="button" aria-pressed={entry.distros.includes(name)} disabled={props.disabled} onClick={() => toggle(i(), name)}>{name}</button>}</For>
        </div>
      </div>}</For>
      <div class="row-buttons"><button class="button" disabled={props.disabled} onClick={() => void add()}>Add folder</button></div>
      <Show when={entries().length === 0}><small>No folder yet. Add one and pick the targets it runs on.</small></Show>
      <Show when={failed() || (distros().length === 0 && !mockMode())}><small class="setting-lock-note">No WSL distro was found. "All" still runs on every distro WSL reports at start.</small></Show>
      <Show when={props.field.help}><small>{props.field.help}</small></Show>
    </div>
  </label>;
}

function SettingField(props: { app: AppState; field: AppSetting; value: unknown; settings: Record<string, unknown>; lock?: AppState["settings_locked"][number]; setValue: (v: unknown) => void; choose: () => void }) {
  const [probe, setProbe] = createSignal<{ ok: boolean; text: string } | null>(null);
  const [probing, setProbing] = createSignal(false);
  const [models, setModels] = createSignal<string[] | null>(null);
  const check = props.field.key === "llm_base_url" ? "endpoint" : props.field.key === "llm_model" ? "model" : null;
  const ask = async (kind: "endpoint" | "model" | "models") => mockMode() ? (kind === "endpoint" ? "HTTP 200" : kind === "model" ? "Model available" : JSON.stringify(["gpt-oss-20b", "qwen3-8b"])) : await api.probeLlm(props.app.id, kind, props.settings);
  const runProbe = async () => {
    setProbing(true);
    try { setProbe({ ok: true, text: await ask(check!) }); }
    catch (error) { setProbe({ ok: false, text: String(error).slice(0, 100) }); }
    finally { setProbing(false); }
  };
  const runModels = async () => {
    setProbing(true);
    try { setModels(JSON.parse(await ask("models"))); setProbe(null); }
    catch (error) { setModels(null); setProbe({ ok: false, text: String(error).slice(0, 100) }); }
    finally { setProbing(false); }
  };
  const value = () => props.lock ? props.lock.value : String(props.value ?? props.field.default ?? "");
  const [picker, setPicker] = createSignal(false);
  const insertLine = (line: string) => {
    const name = line.split("=")[0]?.trim();
    const current = value();
    const present = current.split(/\r?\n/).some(raw => raw.trim().split("=")[0]?.trim() === name);
    if (!name || present) return;
    const kept = current.replace(/\s+$/, "");
    props.setValue(`${kept ? `${kept}\n` : ""}${line}`);
  };
  if (props.field.kind === "folders") return <FolderListField field={props.field} value={props.value ?? props.field.default} disabled={Boolean(props.lock)} setValue={props.setValue} />;
  return <label class="field"><span>{props.field.label}</span><Show when={props.field.kind === "boolean"} fallback={
    <><div class="field-control"><Show when={props.field.kind === "multiline"} fallback={<input classList={{ locked: Boolean(props.lock) }} disabled={Boolean(props.lock)} type={props.field.kind === "number" || props.field.kind === "port" ? "number" : "text"} value={value()} onInput={e => { setProbe(null); props.setValue(props.field.kind === "number" || props.field.kind === "port" ? Number(e.currentTarget.value) : e.currentTarget.value); }} />}><div class="multiline-field"><textarea classList={{ locked: Boolean(props.lock) }} disabled={Boolean(props.lock)} rows={6} value={value()} onInput={e => { setProbe(null); props.setValue(e.currentTarget.value); }} /><Show when={(props.field.suggestions?.length ?? 0) > 0}><button class="button" disabled={Boolean(props.lock)} onClick={() => setPicker(true)}>Suggestions</button></Show></div></Show><Show when={props.field.kind === "path" || props.field.kind === "file"}><button class="button" disabled={Boolean(props.lock)} onClick={props.choose}>Choose</button></Show><Show when={check}><button class="button" disabled={Boolean(props.lock) || probing()} onClick={() => void runProbe()}>{check === "endpoint" ? "Test" : "Check"}</button></Show><Show when={check === "model"}><button class="button" disabled={Boolean(props.lock) || probing()} onClick={() => void runModels()}>Models</button></Show><Show when={probe()}>{result => <span class={`probe-result ${result().ok ? "ok" : "fail"}`} title={result().text}>{result().ok ? "OK" : "FAIL"}: {result().text}</span>}</Show></div><Show when={models()}>{ids => <div class="model-list">{ids().map(id => <button class="button" onClick={() => props.setValue(id)}>{id}</button>)}</div>}</Show></>
  }><input type="checkbox" role="switch" disabled={Boolean(props.lock)} checked={props.lock ? props.lock.value.toLowerCase() === "true" : Boolean(props.value ?? props.field.default)} onChange={e => props.setValue(e.currentTarget.checked)} /></Show><Show when={props.field.kind === "path"}><small>{"{app}"} is this app's folder, for example {"{app}/huggingface"}. Paths inside it are stored that way.</small></Show><Show when={props.field.docs}>{url => <a class="field-docs" href={url()} target="_blank" rel="noreferrer">Configuration reference</a>}</Show><Show when={props.lock}><small class="setting-lock-note">Set by the system environment ({props.lock?.var}). Autark cannot change it.</small></Show><Show when={props.field.help}><small>{props.field.help}</small></Show><Show when={picker()}><SuggestionPicker field={props.field} value={value()} onInsert={insertLine} onClose={() => setPicker(false)} /></Show></label>;
}

/// Picker for the `NAME=value` lines a multiline field accepts. Lines already in
/// the field stay visible but cannot be picked again.
function SuggestionPicker(props: { field: AppSetting; value: string; onInsert: (line: string) => void; onClose: () => void }) {
  const [query, setQuery] = createSignal("");
  let input: HTMLInputElement | undefined;
  onMount(() => input?.focus());
  const used = createMemo(() => {
    const names = new Set<string>();
    for (const raw of props.value.split(/\r?\n/)) {
      const line = raw.trim();
      if (!line || line.startsWith("#")) continue;
      names.add(line.split("=")[0]?.trim() ?? "");
    }
    return names;
  });
  const items = createMemo(() => {
    const q = query().trim().toLowerCase();
    return (props.field.suggestions ?? []).filter(s => !q || `${s.name} ${s.help ?? ""}`.toLowerCase().includes(q));
  });
  const line = (s: SettingSuggestion) => {
    const example = s.example ?? "";
    const value = example && /[\s"']/.test(example) ? `"${example.replace(/"/g, '\\"')}"` : example;
    return `${s.name}=${value}`;
  };
  return (
    <div class="backdrop" tabIndex={-1} onKeyDown={e => { if (e.key === "Escape") props.onClose(); }} onClick={e => { if (e.target === e.currentTarget) props.onClose(); }}>
      <div class="dialog suggestion-dialog" role="dialog" aria-modal="true" aria-label={`${props.field.label} suggestions`}>
        <div class="dialog-title"><div><span class="eyebrow">SUGGESTIONS</span><h2>{props.field.label}</h2></div><button class="icon-button" aria-label="Close suggestions" onClick={props.onClose}><Icon name="close" /></button></div>
        <input ref={input} class="suggestion-search" type="search" placeholder="Search variables" value={query()} onInput={e => setQuery(e.currentTarget.value)} />
        <div class="suggestion-list">
          <For each={items()}>{s => {
            const present = () => used().has(s.name);
            return <div classList={{ "suggestion-row": true, used: present() }}>
              <div class="suggestion-main">
                <span class="suggestion-name">{s.name}</span>
                <Show when={s.help}><small>{s.help}</small></Show>
                <Show when={s.example}><code>{s.example}</code></Show>
              </div>
              <div class="suggestion-actions">
                <Show when={s.docs}>{url => <a class="field-docs" href={url()} target="_blank" rel="noreferrer">Docs</a>}</Show>
                <button class="button" disabled={present()} onClick={() => { props.onInsert(line(s)); props.onClose(); }}>{present() ? "Already set" : "Insert"}</button>
              </div>
            </div>;
          }}</For>
          <Show when={items().length === 0}><p class="suggestion-empty">No suggestion matches.</p></Show>
        </div>
      </div>
    </div>
  );
}
/// Keeps a picked folder portable: anything inside the app folder becomes `{app}/...`.
function asPortable(picked: string, appDir: string) {
  const toSlash = (value: string) => value.replace(/[\\/]+/g, "/").replace(/\/+$/, "");
  const dir = toSlash(appDir).toLowerCase();
  const full = toSlash(picked);
  const lower = full.toLowerCase();
  if (lower === dir) return "{app}";
  if (lower.startsWith(`${dir}/`)) return `{app}${full.slice(dir.length)}`;
  return full;
}
function lineTone(line: string) {
  // A logged command is never an error, even when its text mentions one.
  if (line.startsWith("$ ")) return "tone-command";
  return /error|failed|fatal|stopped/i.test(line) ? "tone-error" : /warning|warn/i.test(line) ? "tone-warning" : /installed|complete|ready/i.test(line) ? "tone-success" : /downloading|extracting|^\s*\d+%/i.test(line) ? "tone-dim" : "";
}

function LogText(props: { line: string }) {
  // Index would otherwise keep the first layout: read the line inside reactive expressions.
  const text = () => props.line.startsWith("$ ") ? props.line.slice(1) : props.line;
  return <><Show when={props.line.startsWith("$ ")}><span class="prompt">$</span></Show>{text() || "\u00a0"}</>;
}
function Icon(props: { name: "menu" | "gridPlus" | "plus" | "close" | "min" | "max" | "pencil" | "trash" | "reload" | "download" | "eye" | "back" | "gear" }) {
  return <svg viewBox="0 0 16 16" aria-hidden="true">{props.name === "menu" ? <path d="M2 4h12M2 8h12M2 12h12" /> : props.name === "plus" ? <path d="M8 2.6v10.8M2.6 8h10.8" /> : props.name === "trash" ? <><path d="M2.6 4.4h10.8" /><path d="M6.2 4.4V2.9h3.6v1.5" /><path d="M4.1 4.4l.7 8.1a1.1 1.1 0 0 0 1.1 1h4.2a1.1 1.1 0 0 0 1.1-1l.7-8.1" /><path d="M6.7 7v4M9.3 7v4" /></> : props.name === "gridPlus" ? <><rect x="1.5" y="1.5" width="5" height="5" rx="1" /><rect x="9.5" y="1.5" width="5" height="5" rx="1" /><rect x="1.5" y="9.5" width="5" height="5" rx="1" /><path d="M12 9v5m-2.5-2.5h5" /></> : props.name === "close" ? <path d="m4 4 8 8m0-8-8 8" /> : props.name === "min" ? <path d="M3 8h10" /> : props.name === "max" ? <rect x="3.2" y="3.2" width="9.6" height="9.6" rx="1" /> : props.name === "reload" ? <><path d="M13 8a5 5 0 1 1-1.5-3.6" /><path d="M13.2 2.6v3.2h-3.2" /></> : props.name === "download" ? <><path d="M8 2.4v7.2" /><path d="m5 7 3 3 3-3" /><path d="M2.8 12.6h10.4" /></> : props.name === "eye" ? <><path d="M1.6 8s2.4-4.1 6.4-4.1S14.4 8 14.4 8s-2.4 4.1-6.4 4.1S1.6 8 1.6 8Z" /><circle cx="8" cy="8" r="2.1" /></> : props.name === "back" ? <><path d="M13 8H3.2" /><path d="m7 3.8-4.2 4.2L7 12.2" /></> : props.name === "gear" ? <><path d="M6.6 1.7h2.8l.4 1.7c.5.2.9.5 1.3.8l1.7-.5 1.4 2.4-1.2 1.3c.1.4.1.9 0 1.3l1.2 1.3-1.4 2.4-1.7-.5c-.4.3-.8.6-1.3.8l-.4 1.7H6.6l-.4-1.7c-.5-.2-.9-.5-1.3-.8l-1.7.5-1.4-2.4 1.2-1.3a5.3 5.3 0 0 1 0-1.3L1.8 6.1l1.4-2.4 1.7.5c.4-.3.8-.6 1.3-.8z" /><circle cx="8" cy="8" r="2" /></> : <><path d="M10.4 3.1 13 5.7" /><path d="M2.4 13.6 3.3 10 10.6 2.7a1.3 1.3 0 0 1 1.8 0l.9.9a1.3 1.3 0 0 1 0 1.8L6 12.8l-3.6.8Z" /></>}</svg>;
}
