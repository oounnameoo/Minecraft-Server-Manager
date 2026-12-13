import { usePermissions } from '../lib/auth';
import { createFileRoute, Link } from '@tanstack/react-router';
import { AlertTriangle, Box, Check, Clock, Copy, Layers, RefreshCw, Search, Server as ServerIcon, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { api, ApiError } from '../api/client';
import type { Server, ServerState } from '../api/types';
import { formatUptimeFromStartedAt } from '../lib/uptime';
import { AppShell } from '../components/app-shell';
import { CopyServerDialog } from '../components/copy-server-dialog';
import { CreateServerDialog } from '../components/create-server-dialog';
import { ImportServerDialog } from '../components/import-server-dialog';
import { HostCapacity } from '../components/host-capacity';
import { RequireAuth } from '../components/require-auth';
import { ServerInstallProgress } from '../components/server-install-progress';
import { StatusBadge } from '../components/status-badge';
import { UpdateAvailableBadge } from '../components/update-available-badge';
import { useUpdateChecker } from '../lib/use-update-checker';
import { ServerQuickActions } from '../components/server-quick-actions';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { Skeleton } from '../components/ui/skeleton';

export const Route = createFileRoute('/dashboard')({ component: DashboardRoute });
type FleetFilter = 'all' | 'running' | 'stopped' | 'attention';

const rowAccent: Record<ServerState, string> = {
  running: 'before:bg-emerald-500',
  starting: 'before:bg-amber-500',
  stopping: 'before:bg-amber-500',
  installing: 'before:bg-sky-500',
  building: 'before:bg-sky-500',
  error: 'before:bg-destructive',
  stopped: 'before:bg-transparent',
};

const iconTone: Record<ServerState, string> = {
  running: 'border-emerald-500/30 bg-emerald-500/12 text-emerald-600 dark:text-emerald-400',
  starting: 'border-amber-500/30 bg-amber-500/12 text-amber-600 dark:text-amber-400',
  stopping: 'border-amber-500/30 bg-amber-500/12 text-amber-600 dark:text-amber-400',
  installing: 'border-sky-500/30 bg-sky-500/12 text-sky-600 dark:text-sky-400',
  building: 'border-sky-500/30 bg-sky-500/12 text-sky-600 dark:text-sky-400',
  error: 'border-destructive/35 bg-destructive/12 text-destructive',
  stopped: 'border-border bg-secondary/60 text-muted-foreground',
};

export function DashboardRoute() {
  const can = usePermissions();
  const { status: updateStatus } = useUpdateChecker();
  const [servers, setServers] = useState<Server[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [imported, setImported] = useState<Server | null>(null);
  const [copyTargetServer, setCopyTargetServer] = useState<Server | null>(null);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<FleetFilter>('all');
  const [refreshing, setRefreshing] = useState(false);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const load = useCallback(async () => {
    setRefreshing(true);
    try { setServers(await api.listServers()); setError(null); }
    catch (err) { setError(err instanceof ApiError ? err.detail : 'Could not load servers. Try refreshing.'); }
    finally { setRefreshing(false); }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const hasActiveServers = servers?.some((s) => ['installing', 'building', 'starting', 'stopping'].includes(s.state));
  useEffect(() => {
    if (!hasActiveServers) return;
    const timer = setInterval(() => void load(), 2500);
    return () => clearInterval(timer);
  }, [hasActiveServers, load]);

  function copyAddress(server: Server) {
    if (typeof window === 'undefined' || !navigator.clipboard || server.host_port <= 0) return;
    const host = window.location.hostname || 'localhost';
    void navigator.clipboard.writeText(`${host}:${server.host_port}`);
    setCopiedId(server.id);
    setTimeout(() => setCopiedId((curr) => (curr === server.id ? null : curr)), 1800);
  }

  const running = servers?.filter((s) => s.state === 'running').length ?? 0;
  const stopped = servers?.filter((s) => s.state === 'stopped').length ?? 0;
  const attention = servers?.filter((s) => s.state === 'error' || s.needs_rebuild).length ?? 0;
  const allocatedRam = servers?.reduce((sum, s) => sum + s.ram_mb, 0) ?? 0;
  const visible = useMemo(() => (servers ?? []).filter((s) => {
    const matchesSearch = `${s.name} ${s.server_type} ${s.version} ${s.host_port}`.toLowerCase().includes(query.toLowerCase().trim());
    return matchesSearch && (filter === 'all' || (filter === 'attention' ? s.state === 'error' || s.needs_rebuild : s.state === filter));
  }), [servers, query, filter]);

  return (
    <RequireAuth>
      <AppShell>
        <div className="page-heading">
          <div>
            <h1 className="page-title">Servers</h1>
            <p className="page-description">Monitor health, manage power states, and jump into your Minecraft instances.</p>
          </div>
          {can('servers.create') && (
            <div className="flex flex-wrap gap-2">
              <ImportServerDialog onImported={(server) => { setImported(server); void load(); }} />
              <CreateServerDialog onCreated={() => void load()} onError={setError} />
            </div>
          )}
        </div>

        {imported && (
          <p role="status" className="mb-5 rounded-xl border border-primary/30 bg-accent px-4 py-3 text-sm text-foreground">
            <Link to="/servers/$id" params={{ id: imported.id }} className="font-semibold text-primary underline underline-offset-4">
              {imported.name}
            </Link>{' '}
            imported successfully and is stopped. Review its settings before starting.
          </p>
        )}

        {error && (
          <div role="alert" className="mb-5 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-destructive/35 bg-destructive/10 px-4 py-3 text-sm text-destructive">
            <p>{error}</p>
            <Button variant="outline" size="sm" onClick={() => void load()} disabled={refreshing}>Try again</Button>
          </div>
        )}

        {servers !== null && (
          <dl className="fleet-summary" aria-label="Fleet summary">
            <div>
              <ServerIcon className="h-3.5 w-3.5 text-muted-foreground" />
              <dt className="sr-only">Total servers</dt>
              <dd><strong>{servers.length}</strong> {servers.length === 1 ? 'server' : 'servers'}</dd>
            </div>
            <div>
              <span className="h-2 w-2 rounded-full bg-emerald-500" aria-hidden="true" />
              <dt className="sr-only">Running</dt>
              <dd><strong>{running}</strong> running</dd>
            </div>
            {stopped > 0 && (
              <div>
                <span className="h-2 w-2 rounded-full bg-muted-foreground/50" aria-hidden="true" />
                <dt className="sr-only">Stopped</dt>
                <dd><strong>{stopped}</strong> stopped</dd>
              </div>
            )}
            <div>
              <Layers className="h-3.5 w-3.5 text-muted-foreground" />
              <dt className="sr-only">Allocated memory</dt>
              <dd><strong>{(allocatedRam / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} GB</strong> allocated RAM</dd>
            </div>
            {attention > 0 && (
              <div className="rounded-full border border-amber-500/30 bg-amber-500/10 px-2.5 py-0.5">
                <AlertTriangle className="h-3.5 w-3.5 text-amber-600 dark:text-amber-400" />
                <dt className="sr-only">Needs attention</dt>
                <dd className="text-amber-800 dark:text-amber-300"><strong>{attention}</strong> need attention</dd>
              </div>
            )}
          </dl>
        )}

        {can('system.read') && <HostCapacity />}

        <section aria-label="Server fleet" className="overflow-hidden rounded-[14px] border bg-card">
          <div className="flex flex-wrap items-center justify-between gap-3 border-b bg-card px-4 py-3.5 sm:px-5">
            <div className="relative w-full sm:max-w-xs">
              <Search className="pointer-events-none absolute left-3 top-2.5 h-4 w-4 text-muted-foreground" />
              <Input
                aria-label="Search servers"
                placeholder="Search by name, software, or port…"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                className="h-9 pl-9 pr-9 text-xs sm:text-sm"
              />
              {query && (
                <button
                  type="button"
                  aria-label="Clear server search"
                  className="absolute right-1 top-0.5 flex h-8 w-8 items-center justify-center rounded-md text-muted-foreground hover:bg-secondary hover:text-foreground"
                  onClick={() => setQuery('')}
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
            </div>
            <div className="flex w-full items-center justify-between gap-2 sm:w-auto">
              <div className="inline-flex flex-wrap items-center gap-0.5 rounded-lg border bg-muted p-0.5" aria-label="Filter servers">
                {([
                  { id: 'all', label: 'All' },
                  { id: 'running', label: 'Running' },
                  { id: 'stopped', label: 'Stopped' },
                  { id: 'attention', label: 'Attention' },
                ] as const).map((item) => (
                  <button
                    type="button"
                    key={item.id}
                    aria-pressed={filter === item.id}
                    onClick={() => setFilter(item.id)}
                    className={`rounded-md px-2.5 py-1.5 text-xs font-medium transition-colors ${
                      filter === item.id
                        ? 'bg-card text-foreground shadow-[0_1px_2px_rgb(15_23_42/8%)] dark:shadow-none ring-1 ring-border'
                        : 'text-muted-foreground hover:bg-card/60 hover:text-foreground'
                    }`}
                  >
                    {item.label}
                  </button>
                ))}
              </div>
              <Button
                variant="ghost"
                size="icon"
                className="h-9 w-9"
                aria-label="Refresh servers"
                title="Refresh servers"
                onClick={() => void load()}
                disabled={refreshing}
              >
                <RefreshCw className={`h-4 w-4 ${refreshing ? 'animate-spin' : ''}`} />
              </Button>
            </div>
          </div>

          {servers === null ? (
            <div className="space-y-3 p-5" aria-label="Loading servers">
              <Skeleton className="h-[72px] w-full" />
              <Skeleton className="h-[72px] w-full" />
              <Skeleton className="h-[72px] w-full" />
            </div>
          ) : servers.length === 0 ? (
            <div className="empty-state">
              <Box />
              <h2 className="section-heading">No servers yet</h2>
              <p>
                {can('servers.create')
                  ? 'Create a server or import an exported server archive to get started.'
                  : 'An administrator can assign servers to your account in Users.'}
              </p>
              <div className="mt-6">
                {can('servers.create') && <CreateServerDialog onCreated={() => void load()} onError={setError} />}
              </div>
            </div>
          ) : visible.length === 0 ? (
            <div className="empty-state">
              <Search />
              <h2 className="section-heading">No matching servers</h2>
              <p>Try another name, software version, port, or status filter.</p>
              <Button variant="outline" size="sm" className="mt-5" onClick={() => { setQuery(''); setFilter('all'); }}>
                Reset filters
              </Button>
            </div>
          ) : (
            <>
              <div className="fleet-row fleet-heading" aria-hidden="true">
                <span>Server</span>
                <span>Status</span>
                <span>Memory</span>
                <span>Host port</span>
                <span className="fleet-actions-heading text-right">Actions</span>
              </div>
              <ul aria-label="Servers">
                {visible.map((server) => (
                  <ServerQuickActions
                    key={server.id}
                    server={server}
                    onCopy={() => setCopyTargetServer(server)}
                    onUpdated={(updated) => setServers((current) => current?.map((item) => item.id === updated.id ? updated : item) ?? null)}
                  >
                    {(actions) => (
                      <li className={`fleet-row group before:absolute before:inset-y-2 before:left-0 before:w-[3px] before:rounded-r-full ${rowAccent[server.state] ?? 'before:bg-transparent'}`}>
                        <div className="flex min-w-0 items-center gap-3.5">
                          <div className={`hidden h-10 w-10 shrink-0 items-center justify-center rounded-xl border sm:flex ${iconTone[server.state] ?? iconTone.stopped}`}>
                            <Box className="h-[18px] w-[18px]" strokeWidth={1.75} />
                          </div>
                          <div className="min-w-0 flex-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <Link
                                to="/servers/$id"
                                params={{ id: server.id }}
                                className="truncate text-sm font-semibold text-foreground transition-colors hover:text-primary"
                              >
                                {server.name}
                              </Link>
                              <UpdateAvailableBadge result={updateStatus?.servers[server.id]} />
                            </div>
                            <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
                              <span className="rounded-md bg-secondary px-1.5 py-0.5 text-[11px] font-medium capitalize text-secondary-foreground">
                                {server.server_type}
                              </span>
                              <span className="font-mono text-xs">{server.version}{server.build ? ` #${server.build}` : ''}</span>
                              <span className="tabular-nums md:hidden">{(server.ram_mb / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} GB</span>
                              {server.host_port > 0 && (
                                <span className="font-mono text-xs md:hidden">:{server.host_port}</span>
                              )}
                            </div>
                            {server.state === 'running' && (server.started_at || server.uptime_seconds != null) && (
                              <p data-testid="dashboard-server-uptime" className="mt-1.5 inline-flex items-center gap-1.5 text-xs font-medium tabular-nums text-emerald-700 dark:text-emerald-400">
                                <Clock className="h-3 w-3" />
                                {formatUptimeFromStartedAt(server.started_at, server.uptime_seconds)} uptime
                              </p>
                            )}
                            {server.needs_rebuild && (
                              <p data-testid="dashboard-rebuild-badge" className="mt-1.5 inline-flex items-center gap-1 text-xs font-medium text-amber-800 dark:text-amber-300">
                                <AlertTriangle className="h-3 w-3" />
                                Rebuild required
                              </p>
                            )}
                            {['installing', 'building'].includes(server.state) && (
                              <div className="mt-2.5">
                                <ServerInstallProgress serverId={server.id} state={server.state} compact />
                              </div>
                            )}
                          </div>
                        </div>

                        <div><StatusBadge state={server.state} /></div>

                        <div className="fleet-secondary">
                          <p className="text-sm font-semibold tabular-nums">
                            {(server.ram_mb / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} GB
                          </p>
                          <p className="mt-0.5 text-xs text-muted-foreground">Allocated</p>
                        </div>

                        <div className="fleet-secondary">
                          {server.host_port > 0 ? (
                            <button
                              type="button"
                              onClick={() => copyAddress(server)}
                              title={`Copy address for ${server.name}`}
                              aria-label={`Copy address for ${server.name}`}
                              className="inline-flex items-center gap-1.5 rounded-lg border border-border/70 bg-muted/70 px-2.5 py-1 font-mono text-xs font-medium tabular-nums text-foreground transition-colors hover:border-primary/40 hover:bg-accent hover:text-accent-foreground"
                            >
                              <span>{server.host_port}</span>
                              {copiedId === server.id ? (
                                <Check className="h-3 w-3 text-emerald-600 dark:text-emerald-400" />
                              ) : (
                                <Copy className="h-3 w-3 opacity-60" />
                              )}
                            </button>
                          ) : (
                            <span className="text-xs text-muted-foreground">Behind proxy</span>
                          )}
                        </div>

                        {actions}
                      </li>
                    )}
                  </ServerQuickActions>
                ))}
              </ul>
            </>
          )}

          {servers !== null && servers.length > 0 && (
            <div aria-live="polite" className="flex items-center justify-between border-t bg-muted/50 px-5 py-3 text-xs tabular-nums text-muted-foreground">
              <span>{visible.length} of {servers.length} {servers.length === 1 ? 'server' : 'servers'}</span>
              {query || filter !== 'all' ? (
                <button type="button" onClick={() => { setQuery(''); setFilter('all'); }} className="font-medium text-primary hover:underline">
                  Clear filters
                </button>
              ) : null}
            </div>
          )}
        </section>

        {copyTargetServer && (
          <CopyServerDialog
            server={copyTargetServer}
            open
            onClose={() => setCopyTargetServer(null)}
            onCopied={() => void load()}
          />
        )}
      </AppShell>
    </RequireAuth>
  );
}
