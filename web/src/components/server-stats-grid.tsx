import { useCallback, useEffect, useState } from 'react';
import { ArrowDown, ArrowUp, Cpu, HardDrive, Layers, Network } from 'lucide-react';
import { api } from '../api/client';
import type { ServerStats } from '../api/types';
import { formatBytes } from '../lib/formatters';
import { hostCPUPercent } from '../lib/metrics';

export function ServerStatsGrid({ serverId, isRunning }: { serverId: string; isRunning: boolean }) {
  const [stats, setStats] = useState<ServerStats | null>(null);
  const fetchStats = useCallback(async () => {
    try { setStats(await api.serverStats(serverId)); } catch { /* Retain the last reading during reconnection. */ }
  }, [serverId]);
  useEffect(() => {
    void fetchStats();
    if (!isRunning) return;
    const interval = setInterval(() => void fetchStats(), 2500);
    return () => clearInterval(interval);
  }, [isRunning, fetchStats]);

  const online = isRunning && (stats?.online ?? false);
  const cpu = online ? hostCPUPercent(stats?.cpu_percent, stats?.cpu_cores) : 0;
  const memory = online ? stats?.memory_bytes ?? 0 : 0;
  const memoryLimit = stats?.memory_limit_bytes ?? 0;
  const memoryPercent = online && memoryLimit > 0 ? stats?.memory_percent ?? 0 : 0;
  const disk = stats?.disk_bytes ?? 0;
  const stateLabel = online ? 'Live' : 'Offline';

  function statusDot(isLive: boolean, label: string) {
    return (
      <span className={`inline-flex items-center gap-1.5 text-[11px] font-medium ${isLive ? 'text-emerald-700 dark:text-emerald-400' : 'text-muted-foreground'}`}>
        <span className={`h-1.5 w-1.5 rounded-full ${isLive ? 'bg-emerald-500' : 'bg-muted-foreground/50'}`} aria-hidden="true" />
        {label}
      </span>
    );
  }

  function meter(value: number | null, label: string) {
    if (value === null) return <div className="mt-3 h-1.5 rounded-full bg-secondary" />;
    const barTone = value > 90 ? 'bg-destructive' : value >= 75 ? 'bg-amber-500' : 'bg-primary';
    return (
      <div
        role="meter"
        aria-label={label}
        aria-valuenow={Number(value.toFixed(1))}
        aria-valuemin={0}
        aria-valuemax={100}
        className="mt-3 h-1.5 overflow-hidden rounded-full bg-secondary"
      >
        <div
          className={`h-full rounded-full transition-[width] duration-300 ${barTone}`}
          style={{ width: `${Math.min(Math.max(value, 0), 100)}%` }}
        />
      </div>
    );
  }

  return (
    <div data-testid="server-stats-grid" className="server-metrics">
      <div data-testid="stat-cpu" className="server-metric">
        <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
          <span>CPU usage</span>
          <span className="flex h-6 w-6 items-center justify-center rounded-md bg-secondary text-muted-foreground">
            <Cpu className="h-3.5 w-3.5" strokeWidth={1.75} />
          </span>
        </div>
        <div className="mt-2.5 flex flex-wrap items-baseline gap-x-2">
          <span data-testid="stat-cpu-value" className="metric-value">
            {cpu === null ? '—' : `${cpu.toFixed(1)}%`}
          </span>
          {online && (stats?.cpu_limit ?? 0) > 0 && (
            <span className="text-xs tabular-nums text-muted-foreground">Limit: {stats?.cpu_limit} cores</span>
          )}
        </div>
        {meter(cpu, 'CPU usage')}
        <div className="mt-2.5 flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span className="tabular-nums">
            {stats?.cpu_cores ? `Of host CPU · ${stats.cpu_cores} cores` : 'Of host CPU'}
          </span>
          {statusDot(cpu !== null && online, cpu === null ? 'Unavailable' : stateLabel)}
        </div>
      </div>

      <div data-testid="stat-mem" className="server-metric">
        <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
          <span>Memory</span>
          <span className="flex h-6 w-6 items-center justify-center rounded-md bg-secondary text-muted-foreground">
            <Layers className="h-3.5 w-3.5" strokeWidth={1.75} />
          </span>
        </div>
        <div className="mt-2.5 flex flex-wrap items-baseline gap-x-2">
          <span data-testid="stat-mem-value" className="metric-value">{formatBytes(memory)}</span>
          {memoryLimit > 0 && (
            <span className="text-xs tabular-nums text-muted-foreground">/ {formatBytes(memoryLimit)}</span>
          )}
        </div>
        {meter(memoryPercent, 'Memory usage')}
        <div className="mt-2.5 flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span className="tabular-nums">{online ? `${memoryPercent.toFixed(1)}% used` : 'Allocated memory'}</span>
          {statusDot(online, stateLabel)}
        </div>
      </div>

      <div data-testid="stat-disk" className="server-metric">
        <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
          <span>Storage</span>
          <span className="flex h-6 w-6 items-center justify-center rounded-md bg-secondary text-muted-foreground">
            <HardDrive className="h-3.5 w-3.5" strokeWidth={1.75} />
          </span>
        </div>
        <div className="mt-2.5 flex flex-wrap items-baseline gap-x-2">
          <span data-testid="stat-disk-value" className="metric-value">{formatBytes(disk)}</span>
          <span className="text-xs text-muted-foreground">used</span>
        </div>
        <p className="mt-4 text-xs leading-5 tabular-nums text-muted-foreground">
          {online && (stats?.disk_read_bytes || stats?.disk_write_bytes)
            ? `Read ${formatBytes(stats?.disk_read_bytes ?? 0)} · Written ${formatBytes(stats?.disk_write_bytes ?? 0)}`
            : 'Server data directory'}
        </p>
      </div>

      <div data-testid="stat-network" className="server-metric">
        <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
          <span>Network transfer</span>
          <span className="flex h-6 w-6 items-center justify-center rounded-md bg-secondary text-muted-foreground">
            <Network className="h-3.5 w-3.5" strokeWidth={1.75} />
          </span>
        </div>
        <div className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-base font-semibold tabular-nums">
          <span className="inline-flex items-center gap-1.5" title="Received">
            <ArrowDown className="h-3.5 w-3.5 text-primary" />
            <span data-testid="stat-network-rx">{formatBytes(online ? stats?.net_rx_bytes ?? 0 : 0)}</span>
          </span>
          <span className="inline-flex items-center gap-1.5" title="Sent">
            <ArrowUp className="h-3.5 w-3.5 text-sky-500 dark:text-sky-400" />
            <span data-testid="stat-network-tx">{formatBytes(online ? stats?.net_tx_bytes ?? 0 : 0)}</span>
          </span>
        </div>
        <div className="mt-4 flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span>Total received / sent</span>
          {statusDot(online, stateLabel)}
        </div>
      </div>
    </div>
  );
}
