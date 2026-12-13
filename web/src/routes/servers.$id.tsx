import { ServerDNSCard } from '../components/server-dns-card';
import { usePermissions } from '../lib/auth';
import { createFileRoute, Link, useBlocker, useNavigate } from '@tanstack/react-router';
import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  Archive,
  ArrowLeft,
  Check,
  CalendarClock,
  ChevronDown,
  Clock,
  Copy,
  Cpu,
  Download,
  FileText,
  FolderOpen,
  Globe,
  HardDrive,
  Loader2,
  Package,
  Play,
  RefreshCw,
  RotateCcw,
  Settings2,
  Square,
  Terminal,
  Trash2,
  Users,
  Zap,
} from 'lucide-react';
import { api, ApiError } from '../api/client';
import type { BackupProgress, Server, ServerState } from '../api/types';
import { useLiveUptime } from '../lib/uptime';
import { AppShell } from '../components/app-shell';
import { Badge } from '../components/ui/badge';
import { RequireAuth } from '../components/require-auth';
import { BackupsPanel } from '../components/backups-panel';
import { ConsoleViewer } from '../components/console-viewer';
import { CopyServerDialog } from '../components/copy-server-dialog';
import { FileManager } from '../components/file-manager';
import { InstallPanel } from '../components/install-panel';
import { LogBrowser } from '../components/log-browser';
import { ModsPanel } from '../components/mods-panel';
import { WorldsPanel } from '../components/worlds-panel';
import { PlayersPanel } from '../components/players-panel';
import { PerformancePanel } from '../components/performance-panel';
import { PropertiesEditor } from '../components/properties-editor';
import { ServerInstallProgress } from '../components/server-install-progress';
import { ServerSettings } from '../components/server-settings';
import { SchedulesPanel } from '../components/schedules-panel';
import { ServerStatsGrid } from '../components/server-stats-grid';
import { StatusBadge } from '../components/status-badge';
import { UpdateAvailableBadge } from '../components/update-available-badge';
import { hasAvailableUpdate, useUpdateChecker } from '../lib/use-update-checker';
import { Button } from '../components/ui/button';
import { Card, CardContent } from '../components/ui/card';
import { Skeleton } from '../components/ui/skeleton';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '../components/ui/dropdown-menu';
import { useModal } from '../components/ui/modal';

export const Route = createFileRoute('/servers/$id')({
  validateSearch: (search: Record<string, unknown>): { tab?: 'schedules' } => ({
    tab: search.tab === 'schedules' ? 'schedules' : undefined,
  }),
  component: ServerDetailRoute,
});

type ServerTab = 'console' | 'performance' | 'logs' | 'players' | 'files' | 'worlds' | 'mods' | 'backups' | 'schedules' | 'settings' | 'overview';

export function ServerDetailRoute() {
  const can = usePermissions();
  const { status: updateStatus } = useUpdateChecker();
  const { id } = Route.useParams();
  const search = Route.useSearch();
  const updateResult = updateStatus?.servers[id];
  const navigate = useNavigate();
  const [tab, setTab] = useState<ServerTab>(search.tab ?? 'console');
  useEffect(() => { setTab(search.tab ?? 'console'); }, [id, search.tab]);
  const [server, setServer] = useState<Server | null>(null);
  const [statusState, setStatusState] = useState<ServerState | null>(null);
  const [statusStartedAt, setStatusStartedAt] = useState<string | null | undefined>(undefined);
  const [statusUptimeSeconds, setStatusUptimeSeconds] = useState<number | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<boolean>(false);
  const [copiedAddress, setCopiedAddress] = useState(false);
  const [copyDialogOpen, setCopyDialogOpen] = useState(false);
  const { confirm, dialog } = useModal();
  const [nbtDirty, setNBTDirty] = useState(false);
  useBlocker({
    shouldBlockFn: async () => nbtDirty && !(await confirm('Discard unsaved NBT changes before leaving this server?', { title: 'Discard changes', confirmLabel: 'Discard', destructive: true })),
    enableBeforeUnload: false,
  });
  async function switchTab(next: ServerTab) {
    if (next === tab) return;
    if (nbtDirty && !(await confirm('Discard unsaved NBT changes?', { title: 'Discard changes', confirmLabel: 'Discard', destructive: true }))) return;
    setNBTDirty(false);
    setTab(next);
  }

  const [dnsAddress, setDnsAddress] = useState<string>('');
  const [copiedDns, setCopiedDns] = useState(false);
  const [backupProgress, setBackupProgress] = useState<BackupProgress | null>(null);
  const [cancellingBackup, setCancellingBackup] = useState(false);
  const isBackingUp = !!(
    backupProgress &&
    backupProgress.stage !== 'completed' &&
    backupProgress.stage !== 'failed'
  );

  const state = statusState ?? server?.state ?? 'stopped';
  const isRunning = state === 'running';
  const isInstalling = state === 'installing' || state === 'building';
  const isActive = isRunning || isInstalling;
  const effectiveStartedAt = statusStartedAt !== undefined ? statusStartedAt : server?.started_at;
  const effectiveUptimeSec = statusUptimeSeconds !== undefined ? statusUptimeSeconds : server?.uptime_seconds;
  const liveUptime = useLiveUptime(effectiveStartedAt, effectiveUptimeSec, isRunning);
  const tabPermissions: Record<ServerTab, string> = {
    overview: 'servers.view', console: 'console.read', performance: 'performance.read', logs: 'logs.read', players: 'players.read', files: 'files.read', worlds: 'worlds.read', mods: 'mods.read', backups: 'backups.read', schedules: 'schedules.read', settings: 'servers.edit',
  };
  const canSeeTab = (candidate: ServerTab) => candidate === 'settings' ? can('servers.edit', id) || can('servers.rebuild', id) || can('dns.manage', id) : can(tabPermissions[candidate], id);
  const effectiveTab = canSeeTab(tab) && tab !== 'overview' ? tab
    : (Object.keys(tabPermissions) as ServerTab[]).find((candidate) => candidate !== 'overview' && canSeeTab(candidate)) ?? 'overview';

  const loadDns = useCallback(async (sid: string) => {
    try {
      const res = await api.getServerDNS(sid);
      if (res.join_address && res.record) {
        setDnsAddress(res.join_address);
      } else {
        setDnsAddress('');
      }
    } catch {
      setDnsAddress('');
    }
  }, []);

  const loadServer = useCallback(async () => {
    setError(null);
    try {
      const s = await api.getServer(id);
      setServer(s);
      setStatusState(s.state);
      setStatusStartedAt(s.started_at);
      setStatusUptimeSeconds(s.uptime_seconds);
      if (can('dns.read', id)) void loadDns(id);
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to load server');
    }
  }, [id, loadDns, can]);

  const pollStatus = useCallback(async () => {
    if (!server) return;
    try {
      const status = await api.serverStatus(id);
      setStatusState(status.state);
      if (status.started_at !== undefined) {
        setStatusStartedAt(status.started_at);
      }
      if (status.uptime_seconds !== undefined) {
        setStatusUptimeSeconds(status.uptime_seconds);
      }
    } catch {
      /* keep last known */
    }
  }, [id, server]);

  useEffect(() => {
    void loadServer();
  }, [loadServer]);

  useEffect(() => {
    if (!server) return;
    void pollStatus();
    const interval = isInstalling ? 2000 : 3000;
    const timer = setInterval(() => void pollStatus(), interval);
    return () => clearInterval(timer);
  }, [server, pollStatus, isInstalling]);

  useEffect(() => {
    let cancelled = false;
    api
      .getBackupProgress(id)
      .then((res) => {
        if (!cancelled && res.active && res.progress) {
          setBackupProgress(res.progress);
        }
      })
      .catch(() => {});

    const unsub = api.subscribeBackupEvents(id, (p) => {
      if (!cancelled) {
        setBackupProgress(p);
        if (p.stage === 'completed' || p.stage === 'failed') {
          void loadServer();
          void pollStatus();
        }
      }
    });

    return () => {
      cancelled = true;
      unsub();
    };
  }, [id, loadServer, pollStatus]);

  const run = useCallback(
    async (fn: () => Promise<Server>) => {
      if (!server) return;
      setBusy(true);
      setError(null);
      try {
        const updated = await fn();
        setServer(updated);
        setStatusState(updated.state);
        setStatusStartedAt(updated.started_at);
        setStatusUptimeSeconds(updated.uptime_seconds);
      } catch (err) {
        if (
          err instanceof ApiError &&
          (err.code === 'world_busy' ||
            err.detail.toLowerCase().includes('busy') ||
            err.detail.toLowerCase().includes('backup'))
        ) {
          setError(
            'Server is currently backing up or busy with a background task. Power controls will resume once it completes.',
          );
        } else {
          setError(err instanceof ApiError ? err.detail : 'Action failed');
        }
      } finally {
        setBusy(false);
      }
    },
    [server],
  );

  async function handleForceCancelBackup() {
    if (!server) return;
    const confirmed = await confirm(
      'Force cancel the active backup operation? Any partial archive will be removed and server locks will be released immediately.',
      {
        title: 'Force cancel backup',
        confirmLabel: 'Force cancel',
        destructive: true,
      },
    );
    if (!confirmed) return;

    setCancellingBackup(true);
    try {
      await api.cancelBackup(server.id);
      setBackupProgress(null);
      void loadServer();
      void pollStatus();
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Could not cancel backup');
    } finally {
      setCancellingBackup(false);
    }
  }

  async function handleDelete() {
    if (!server) return;
    const confirmed = await confirm(`Delete server "${server.name}"? This action cannot be undone.`, {
      title: 'Delete server',
      confirmLabel: 'Delete',
      destructive: true,
    });
    if (!confirmed) return;
    try {
      await api.deleteServer(server.id);
      void navigate({ to: '/dashboard', replace: true });
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to delete server');
    }
  }

  async function handleRecreate() {
    if (!server) return;
    const isOnline = isRunning || isInstalling || state === 'starting';
    const confirmed = await confirm(
      isOnline
        ? `Rebuild the container for "${server.name}"? This will shut down the server gracefully, recreate the container with updated settings, and boot it back up.`
        : `Rebuild the container for "${server.name}"? This will recreate the container with updated settings.`,
      {
        title: 'Rebuild container',
        confirmLabel: isOnline ? 'Rebuild & Restart' : 'Rebuild',
        destructive: false,
      },
    );
    if (!confirmed) return;
    try {
      setBusy(true);
      setError(null);
      const updated = await api.recreateServer(server.id);
      setServer(updated);
      setStatusState(updated.state);
      setStatusStartedAt(updated.started_at ?? null);
      setStatusUptimeSeconds(updated.uptime_seconds ?? 0);
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to rebuild container');
    } finally {
      setBusy(false);
    }
  }

  async function handleKill() {
    if (!server) return;
    const confirmed = await confirm(
      `Force-kill "${server.name}"? This terminates the container immediately without saving worlds. Use only if unresponsive.`,
      { title: 'Force-kill server', confirmLabel: 'Force-kill', destructive: true },
    );
    if (!confirmed) return;
    try {
      setBusy(true);
      setError(null);
      const updated = await api.killServer(server.id);
      setServer(updated);
      setStatusState(updated.state);
      setStatusStartedAt(null);
      setStatusUptimeSeconds(0);
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to kill server');
    } finally {
      setBusy(false);
    }
  }

  function handleExport() {
    if (!server) return;
    api.exportServer(server.id, server.name);
  }

  function copyDnsAddress() {
    if (!dnsAddress) return;
    void navigator.clipboard.writeText(dnsAddress);
    setCopiedDns(true);
    setTimeout(() => setCopiedDns(false), 2000);
  }

  function copyAddress() {
    if (!server) return;
    let address = '';
    if (server.host_port > 0) {
      const host = typeof window !== 'undefined' && window.location.hostname ? window.location.hostname : 'localhost';
      address = `${host}:${server.host_port}`;
    } else {
      const cPort =
        server.server_type === 'geysermc'
          ? 19132
          : server.server_type === 'velocity' ||
              server.server_type === 'waterfall' ||
              server.server_type === 'bungeecord'
            ? 25577
            : 25565;
      address = `mcm-${server.id}:${cPort}`;
    }
    void navigator.clipboard.writeText(address);
    setCopiedAddress(true);
    setTimeout(() => setCopiedAddress(false), 2000);
  }

  if (!server) {
    return (
      <RequireAuth>
        <AppShell>
          <div aria-label="Loading server details" className="space-y-6">
            {error ? <div role="alert" className="rounded-lg border border-destructive/30 p-6"><p className="text-destructive">{error}</p><Button variant="outline" className="mt-4" onClick={() => void loadServer()}>Try again</Button></div> : <><Skeleton className="h-28" /><Skeleton className="h-32" /><Skeleton className="h-96" /></>}
          </div>
        </AppShell>
      </RequireAuth>
    );
  }

  const TABS: { id: ServerTab; label: string; icon: typeof Terminal }[] = [
    { id: 'console', label: 'Console', icon: Terminal },
    { id: 'performance', label: 'Performance', icon: Activity },
    { id: 'logs', label: 'Logs', icon: FileText },
    { id: 'players', label: 'Players', icon: Users },
    { id: 'files', label: 'Files', icon: FolderOpen },
    { id: 'worlds', label: 'Worlds', icon: Globe },
    { id: 'mods', label: 'Mods & Plugins', icon: Package },
    { id: 'backups', label: 'Backups', icon: Archive },
    { id: 'schedules', label: 'Schedules', icon: CalendarClock },
    { id: 'settings', label: 'Settings', icon: Settings2 },
  ].filter((entry) => canSeeTab(entry.id as ServerTab)) as { id: ServerTab; label: string; icon: typeof Terminal }[];

  return (
    <>
      {dialog}
      <RequireAuth>
        <AppShell>
          {/* Breadcrumbs */}
          <div className="mb-4 flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
            <Link
              to="/dashboard"
              className="inline-flex items-center gap-1.5 rounded-md px-1.5 py-1 transition-colors hover:bg-secondary hover:text-foreground"
            >
              <ArrowLeft className="h-3.5 w-3.5" /> Servers
            </Link>
            <span className="opacity-50">/</span>
            <span className="truncate font-medium text-foreground">{server.name}</span>
          </div>

          {/* Hero Header Card */}
          <div
            className={`relative mb-6 overflow-hidden rounded-[14px] border bg-card p-5 sm:p-6 before:absolute before:inset-x-0 before:top-0 before:h-[2px] ${
              isBackingUp || isInstalling
                ? 'before:bg-sky-500'
                : state === 'running'
                  ? 'before:bg-emerald-500'
                  : state === 'starting' || state === 'stopping'
                    ? 'before:bg-amber-500'
                    : state === 'error'
                      ? 'before:bg-destructive'
                      : 'before:bg-border'
            }`}
          >
            <div className="flex flex-col gap-5 lg:flex-row lg:items-center lg:justify-between">
              {/* Left specs & title */}
              <div className="min-w-0 space-y-3">
                <div className="flex flex-wrap items-center gap-2.5">
                  <h1 className="truncate text-2xl font-semibold tracking-tight text-foreground sm:text-[1.75rem]">
                    {server.name}
                  </h1>
                  {isBackingUp ? (
                    <Badge className="inline-flex shrink-0 items-center gap-1.5 rounded-full border-sky-500/30 bg-sky-500/12 px-2.5 py-0.5 text-xs font-medium capitalize text-sky-800 dark:text-sky-300">
                      <Loader2 className="h-3 w-3 animate-spin" />
                      Backing up ({backupProgress?.percent ?? 0}%)
                    </Badge>
                  ) : (
                    <StatusBadge state={state} />
                  )}
                  <UpdateAvailableBadge result={updateResult} />
                  {server.needs_rebuild && (
                    <span
                      data-testid="header-rebuild-badge"
                      className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/12 px-2.5 py-0.5 text-xs font-medium text-amber-800 dark:text-amber-300"
                    >
                      <RotateCcw className="h-3 w-3" />
                      Rebuild required
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                  {/* Server type & version */}
                  <span className="inline-flex items-center gap-1.5 rounded-lg border bg-muted/60 px-2.5 py-1 font-medium text-foreground">
                    <Activity className="h-3.5 w-3.5 text-primary" />
                    <span className="capitalize">{server.server_type}</span>
                    <span className="font-mono text-xs text-muted-foreground">
                      {server.version}{server.build ? ` #${server.build}` : ''}
                    </span>
                  </span>

                  {/* Click to copy SRV join address if active */}
                  {dnsAddress && (
                    <button
                      type="button"
                      onClick={copyDnsAddress}
                      title="Minecraft SRV join address — click to copy"
                      className="inline-flex items-center gap-1.5 rounded-lg border border-primary/35 bg-accent px-2.5 py-1 text-xs font-medium text-accent-foreground transition-colors hover:bg-accent/80"
                    >
                      <Globe className="h-3.5 w-3.5" />
                      <span className="font-mono font-semibold">{dnsAddress}</span>
                      {copiedDns ? (
                        <Check className="h-3 w-3 text-emerald-600 dark:text-emerald-400" />
                      ) : (
                        <Copy className="h-3 w-3 opacity-70" />
                      )}
                      {copiedDns && (
                        <span className="text-[11px] font-medium text-emerald-700 dark:text-emerald-300">Copied</span>
                      )}
                    </button>
                  )}

                  {/* Click to copy host & port address */}
                  <button
                    type="button"
                    onClick={copyAddress}
                    title={server.host_port > 0 ? "Click to copy host and port" : "Click to copy internal container network address"}
                    className="inline-flex items-center gap-1.5 rounded-lg border bg-muted/60 px-2.5 py-1 text-xs text-foreground transition-colors hover:border-primary/40 hover:bg-accent hover:text-accent-foreground"
                  >
                    <span className="font-mono">
                      {server.host_port > 0 ? `Port ${server.host_port}` : `Behind proxy (mcm-${server.id.slice(0, 8)})`}
                    </span>
                    {copiedAddress ? (
                      <Check className="h-3 w-3 text-emerald-600 dark:text-emerald-400" />
                    ) : (
                      <Copy className="h-3 w-3 opacity-65" />
                    )}
                    {copiedAddress && (
                      <span className="text-[11px] font-medium text-emerald-700 dark:text-emerald-300">Copied</span>
                    )}
                  </button>

                  {/* RAM limit */}
                  <span className="inline-flex items-center gap-1.5 rounded-lg border bg-muted/60 px-2.5 py-1 tabular-nums">
                    <HardDrive className="h-3.5 w-3.5 text-muted-foreground" />
                    {(server.ram_mb / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} GB RAM
                  </span>

                  {/* CPU limit if configured */}
                  {server.cpu_limit > 0 && (
                    <span className="inline-flex items-center gap-1.5 rounded-lg border bg-muted/60 px-2.5 py-1 tabular-nums">
                      <Cpu className="h-3.5 w-3.5 text-muted-foreground" />
                      {server.cpu_limit} CPU
                    </span>
                  )}

                  {/* Live Uptime */}
                  {isRunning && liveUptime && (
                    <span
                      data-testid="server-uptime"
                      className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/30 bg-emerald-500/12 px-2.5 py-1 text-xs font-medium tabular-nums text-emerald-700 dark:text-emerald-400"
                      title={
                        effectiveStartedAt
                          ? `Started: ${new Date(effectiveStartedAt).toLocaleString()}`
                          : 'Server is running'
                      }
                    >
                      <Clock className="h-3.5 w-3.5" />
                      <span>Uptime: {liveUptime}</span>
                    </span>
                  )}
                </div>
              </div>

              {/* Right Power Actions */}
              <div className="flex flex-wrap items-center gap-2 lg:justify-end">
                {isBackingUp ? (
                  <Button size="sm" disabled className="gap-1.5" title="Server is currently backing up. Power controls will resume once the backup completes.">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    <span>Backing up…</span>
                  </Button>
                ) : state === 'starting' || state === 'stopping' ? (
                  <Button size="sm" disabled><RefreshCw className="h-4 w-4 animate-spin" />{state === 'starting' ? 'Starting…' : 'Stopping…'}</Button>
                ) : !isActive ? (
                  <Button
                    variant="default"
                    size="sm"
                    className="gap-1.5"
                    disabled={busy || !can('servers.power', id)}
                    onClick={() => void run(() => api.startServer(server.id))}
                  >
                    <Play className={`h-4 w-4 ${busy ? 'animate-spin' : ''}`} />
                    <span>Start Server</span>
                  </Button>
                ) : (
                  <>
                    <Button
                      variant="outline"
                      size="sm"
                      className="gap-1.5"
                      disabled={busy || !can('servers.power', id)}
                      onClick={() => void run(() => api.stopServer(server.id))}
                    >
                      <Square className="h-3.5 w-3.5 text-amber-500" />
                      <span>Stop</span>
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      className="gap-1.5"
                      disabled={busy || !can('servers.power', id) || isInstalling}
                      onClick={() => void run(() => api.restartServer(server.id))}
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${busy ? 'animate-spin' : ''}`} />
                      <span>Restart</span>
                    </Button>
                  </>
                )}

                {/* More actions dropdown */}
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <Button variant="outline" size="sm" className="gap-1 px-2.5">
                      <span>Actions</span>
                      <ChevronDown className="h-3.5 w-3.5" />
                    </Button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end" className="w-52">
                    <DropdownMenuItem disabled={!can('servers.export', id)} onSelect={handleExport}>
                      <Download className="h-4 w-4 mr-2" />
                      <span>Export server (.zip)</span>
                    </DropdownMenuItem>
                    <DropdownMenuItem disabled={busy || isBackingUp || !can('servers.copy', id)} onSelect={() => setCopyDialogOpen(true)}>
                      <Copy className="h-4 w-4 mr-2" />
                      <span>Copy server</span>
                    </DropdownMenuItem>
                    <DropdownMenuItem disabled={busy || isBackingUp || !can('servers.rebuild', id)} onSelect={() => void handleRecreate()}>
                      <RotateCcw className="h-4 w-4 mr-2" />
                      <span>Rebuild container</span>
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      disabled={busy || isBackingUp || !can('servers.power', id) || state === 'stopped' || state === 'stopping'}
                      onSelect={() => void handleKill()}
                      className="text-destructive focus:text-destructive"
                    >
                      <Zap className="h-4 w-4 mr-2" />
                      <span>Force-kill server</span>
                    </DropdownMenuItem>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem
                      disabled={busy || isBackingUp || !can('servers.delete', id)}
                      onSelect={() => void handleDelete()}
                      className="text-destructive focus:text-destructive"
                    >
                      <Trash2 className="h-4 w-4 mr-2" />
                      <span>Delete server</span>
                    </DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              </div>
            </div>
          </div>

          {hasAvailableUpdate(updateResult) && <div className="mb-5 space-y-3 rounded-[14px] border bg-card p-4 text-sm">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="min-w-0 space-y-1">
                {updateResult?.software?.available && <p className="break-words">Server software: <strong>{updateResult.software.latest_version}{updateResult.software.latest_build ? ` (Build ${updateResult.software.latest_build})` : ''}</strong> available.</p>}
                {!!Object.keys(updateResult?.mods?.updates ?? {}).length && <p>{Object.keys(updateResult?.mods?.updates ?? {}).length} plugin/mod {Object.keys(updateResult?.mods?.updates ?? {}).length === 1 ? 'update' : 'updates'} available.</p>}
                <p className="text-xs text-muted-foreground">Checked {updateResult?.checked_at ? new Date(updateResult.checked_at).toLocaleString() : ''}. Review compatibility before applying updates.</p>
              </div>
              <div className="flex flex-wrap gap-2">
                {updateResult?.software?.available && <Button variant="outline" size="sm" onClick={() => void switchTab('settings')}>Review software</Button>}
                {!!Object.keys(updateResult?.mods?.updates ?? {}).length && <Button variant="outline" size="sm" onClick={() => void switchTab('mods')}>Review plugins / mods</Button>}
              </div>
            </div>
            {updateResult?.error && <p role="status" className="text-xs text-amber-800 dark:text-amber-300">Some checks failed. Showing last known updates.</p>}
          </div>}

          {isBackingUp && (
            <div className="mb-5 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-sky-500/30 bg-sky-500/10 p-3.5 text-xs font-medium text-sky-900 dark:text-sky-200">
              <div className="flex items-center gap-2.5 truncate">
                <Loader2 className="h-4 w-4 animate-spin text-sky-600 dark:text-sky-400 shrink-0" />
                <span className="truncate">
                  <strong className="capitalize">{backupProgress?.operation || 'Backup'}:</strong> {backupProgress?.message || 'Archiving server world data…'}
                </span>
              </div>
              <div className="flex items-center gap-3 shrink-0">
                {backupProgress?.percent !== undefined && (
                  <span className="font-bold tabular-nums text-sky-700 dark:text-sky-300">
                    {backupProgress.percent}%
                  </span>
                )}
                {can('backups.create', server.id) && (
                  <Button
                    size="sm"
                    variant="destructive"
                    className="h-7 text-xs px-2.5 font-semibold"
                    disabled={cancellingBackup}
                    onClick={() => void handleForceCancelBackup()}
                  >
                    {cancellingBackup && <Loader2 className="h-3 w-3 animate-spin mr-1" />}
                    Force Cancel
                  </Button>
                )}
              </div>
            </div>
          )}

          {/* Installation Progress Banner */}
          {updateResult?.software?.reason && <p className="mb-5 text-sm text-muted-foreground">Software checks: {updateResult.software.reason}</p>}
          {isInstalling && (
            <ServerInstallProgress serverId={server.id} state={state} />
          )}

          {error && (
            <Card className="mb-5 border-destructive/50 bg-destructive/10">
              <CardContent className="pt-6 text-sm text-destructive">{error}</CardContent>
            </Card>
          )}

          {server.needs_rebuild && (
            <div
              data-testid="rebuild-warning-banner"
              className="mb-5 flex flex-col gap-3 rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 text-amber-950 dark:border-amber-500/30 dark:bg-amber-950/30 dark:text-amber-200 sm:flex-row sm:items-center sm:justify-between"
            >
              <div className="flex items-start gap-3">
                <AlertTriangle className="mt-0.5 h-5 w-5 shrink-0 text-amber-600 dark:text-amber-400" />
                <div className="space-y-1 text-sm">
                  <p className="font-semibold text-amber-900 dark:text-amber-200">
                    Container rebuild required
                  </p>
                  <p className="text-xs text-amber-800/90 dark:text-amber-300/90">
                    Memory or container settings have changed since this container was provisioned. Rebuild the container to apply your changes.
                  </p>
                  {server.rebuild_reasons && server.rebuild_reasons.length > 0 && (
                    <ul className="mt-1.5 list-disc pl-4 text-xs space-y-0.5 text-amber-800/80 dark:text-amber-300/80">
                      {server.rebuild_reasons.map((r, i) => (
                        <li key={i}>{r}</li>
                      ))}
                    </ul>
                  )}
                </div>
              </div>
              <Button
                variant="outline"
                size="sm"
                disabled={busy || !can('servers.rebuild', id)}
                onClick={() => void handleRecreate()}
                className="shrink-0 gap-1.5 border-amber-500/40 bg-amber-500/20 text-amber-900 hover:bg-amber-500/30 hover:text-amber-950 dark:border-amber-400/40 dark:bg-amber-500/20 dark:text-amber-100 dark:hover:bg-amber-500/30 font-medium"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                <span>Rebuild container</span>
              </Button>
            </div>
          )}

          {/* Server Stats Grid (CPU, MEM, Disk, Network) */}
          {can('performance.read', id) && <ServerStatsGrid serverId={server.id} isRunning={isRunning} />}

          {/* Tab Navigation */}
          <div
            className="workspace-tabs"
            role="tablist"
            aria-label="Server sections"
          >
            {TABS.map((t) => {
              const Icon = t.icon;
              const isSelected = effectiveTab === t.id;
              return (
                <button
                  key={t.id}
                  type="button"
                  onClick={() => void switchTab(t.id)}
                  role="tab"
                  aria-selected={isSelected}
                  id={`server-tab-${t.id}`}
                  aria-controls="server-workspace-panel"
                  tabIndex={isSelected ? 0 : -1}
                  onKeyDown={(event) => {
                    const index = TABS.findIndex((item) => item.id === effectiveTab);
                    const next = event.key === 'ArrowRight' ? (index + 1) % TABS.length : event.key === 'ArrowLeft' ? (index - 1 + TABS.length) % TABS.length : event.key === 'Home' ? 0 : event.key === 'End' ? TABS.length - 1 : -1;
                    if (next < 0) return;
                    event.preventDefault();
                    void switchTab(TABS[next].id);
                    document.getElementById(`server-tab-${TABS[next].id}`)?.focus();
                  }}
                  className="inline-flex shrink-0 items-center gap-2 text-sm font-medium"
                >
                  <Icon className={`h-4 w-4 ${isSelected ? 'text-primary' : 'opacity-80'}`} />
                  <span>{t.label}</span>
                </button>
              );
            })}
          </div>

          {/* Tab Panes */}
          <div id="server-workspace-panel" role="tabpanel" aria-labelledby={`server-tab-${effectiveTab}`} tabIndex={0} className="outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-lg">
          {effectiveTab === 'overview' && <p className="py-6 text-sm text-muted-foreground">You can view this server’s status. An administrator can grant access to additional server tools.</p>}
          {effectiveTab === 'worlds' && <WorldsPanel key={server.id} serverId={server.id} state={state} serverType={server.server_type} />}
          {effectiveTab === 'schedules' && <SchedulesPanel key={server.id} serverId={server.id} />}
          {effectiveTab === 'performance' && <PerformancePanel key={server.id} serverId={server.id} isRunning={isRunning} />}
          {effectiveTab === 'console' && (
            <ConsoleViewer serverId={server.id} running={isRunning} canSend={can('console.write', id)} />
          )}

          {effectiveTab === 'logs' && (
            <LogBrowser key={server.id} serverId={server.id} />
          )}

          {effectiveTab === 'players' && (
            <PlayersPanel server={{ ...server, state }} onNBTDirtyChange={setNBTDirty} />
          )}

          {effectiveTab === 'files' && (
            <FileManager server={{ ...server, state }} onNBTDirtyChange={setNBTDirty} />
          )}

          {effectiveTab === 'mods' && (
            <ModsPanel server={server} />
          )}

          {effectiveTab === 'backups' && (
            <BackupsPanel server={server} />
          )}

          {effectiveTab === 'settings' && (
            <div className="space-y-6">
              <div>
                <h2 className="text-lg font-semibold tracking-tight">Server configuration</h2>
                <p className="mt-1 text-sm text-muted-foreground">
                  Manage resources, network ports, server software, and server.properties.
                </p>
              </div>

              <div className="grid items-start gap-6 xl:grid-cols-[minmax(0,1.5fr)_minmax(340px,1fr)]">
                {can('servers.edit', id) && <ServerSettings
                  key={`${server.name}-${server.ram_mb}-${server.host_port}-${server.needs_rebuild}`}
                  server={server}
                  onSaved={(s) => {
                    setServer(s);
                    setStatusState(s.state);
                    setStatusStartedAt(s.started_at);
                    if (can('dns.read', id)) void loadDns(id);
                  }}
                  onRebuild={() => void handleRecreate()}
                  onDnsChanged={(addr) => setDnsAddress(addr)}
                />}
                {!can('servers.edit', id) && can('dns.read', id) && <ServerDNSCard server={server} onDnsChanged={setDnsAddress} />}
                {can('servers.rebuild', id) && <InstallPanel
                  serverId={server.id}
                  serverType={server.server_type}
                  onInstalled={loadServer}
                />}
              </div>

              <div className="pt-2">
                {can('files.read', id) && <PropertiesEditor key={`${server.id}-${server.host_port}`} server={server} />}
              </div>
            </div>
          )}

          </div>
          {server && (
            <CopyServerDialog
              server={server}
              open={copyDialogOpen}
              onClose={() => setCopyDialogOpen(false)}
              onCopied={(newServer) => {
                void navigate({ to: '/servers/$id', params: { id: newServer.id } });
              }}
            />
          )}
        </AppShell>
      </RequireAuth>
    </>
  );
}

