import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { Loader2, Sparkles } from 'lucide-react';
import { api, ApiError } from '../api/client';
import type { InstallInfo, ServerType, TaskProgress, VersionInfo, VersionMeta } from '../api/types';
import { sortServerBuilds, sortServerVersions } from '../lib/server-releases';
import { Button } from './ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from './ui/card';
import { Label } from './ui/label';
import { ProgressBar } from './ui/progress';
import { Select } from './ui/select';
import { useModal } from './ui/modal';

export function InstallPanel({
  serverId,
  serverType,
  onInstalled,
}: {
  serverId: string;
  serverType: ServerType;
  onInstalled: () => void;
}) {
  const [info, setInfo] = useState<InstallInfo | null>(null);
  const [versions, setVersions] = useState<VersionMeta[]>([]);
  const [builds, setBuilds] = useState<VersionInfo[]>([]);
  const [version, setVersion] = useState('');
  const [build, setBuild] = useState('');
  const [loading, setLoading] = useState(true);
  const [loadingBuilds, setLoadingBuilds] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [installProgress, setInstallProgress] = useState<TaskProgress | null>(null);
  const { confirm, dialog } = useModal();

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [i, v] = await Promise.all([api.installInfo(serverId), api.jarVersions(serverType)]);
      setInfo(i);
      const sorted = sortServerVersions(v);
      const curVer = i.version ?? (i as any)?.server?.version ?? sorted[0]?.name ?? '';
      const curBuild = i.build ?? (i as any)?.server?.build ?? '';
      const mergedVersions = curVer && !sorted.some((x) => x.name === curVer)
        ? [{ name: curVer }, ...sorted]
        : sorted;
      setVersions(mergedVersions);
      setVersion(curVer);
      setBuild(curBuild);
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to load install info');
    } finally {
      setLoading(false);
    }
  }, [serverId, serverType]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!version) return;
    let cancelled = false;
    setLoadingBuilds(true);
    api
      .jarBuilds(serverType, version)
      .then((b) => {
        if (cancelled) return;
        const sorted = sortServerBuilds(b);
        const curVersion = info?.version ?? (info as any)?.server?.version;
        const curBuild = info?.build ?? (info as any)?.server?.build;
        const mergedBuilds =
          curVersion === version && curBuild && !sorted.some((x) => x.build === curBuild)
            ? [{ version, build: curBuild, display: String(curBuild) }, ...sorted]
            : sorted;
        setBuilds(mergedBuilds);
        setBuild(
          curVersion === version && curBuild && mergedBuilds.some((x) => x.build === curBuild)
            ? curBuild
            : mergedBuilds[0]?.build ?? '',
        );
      })
      .catch((err) => !cancelled && setError(err instanceof ApiError ? err.detail : 'Failed to load builds'))
      .finally(() => !cancelled && setLoadingBuilds(false));
    return () => {
      cancelled = true;
    };
  }, [version, serverType, info]);

  const isInstalled = Boolean(info?.installed || (info as any)?.server?.container_id);
  const installedVer = info?.version ?? (info as any)?.server?.version;
  const installedBuild = info?.build ?? (info as any)?.server?.build;

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    if (!version || !build) return;

    const action = isInstalled ? 'upgrade' : 'install';
    const confirmed = await confirm(
      `Are you sure you want to ${action} the server jar ${version} (build ${build})? ` +
        (isInstalled
          ? 'This will replace the currently installed jar and may restart the server.'
          : 'This will create the server container and download the jar.'),
      { title: `${action === 'upgrade' ? 'Upgrade' : 'Install'} server jar`, confirmLabel: action === 'upgrade' ? 'Upgrade' : 'Install', destructive: action === 'upgrade' },
    );
    if (!confirmed) return;

    setBusy(true);
    setError(null);
    setInstallProgress({
      server_id: serverId,
      operation: 'server_install',
      stage: 'preparing',
      stage_title: isInstalled ? `Upgrading ${serverType} to ${version}...` : `Installing ${serverType} ${version}...`,
      percent: 0,
      message: 'Starting server software installation...',
    });

    const unsub = api.subscribeTaskEvents(serverId, (task) => {
      if (task.operation === 'server_install') {
        setInstallProgress(task);
      }
    });
    const pollTimer = window.setInterval(() => {
      void api.getTaskProgress(serverId).then((res) => {
        if (res.active && res.progress?.operation === 'server_install') {
          setInstallProgress(res.progress);
        }
      }).catch(() => {});
    }, 1000);

    try {
      setInfo(await api.installServer(serverId, { version, build }));
      onInstalled();
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Failed to install');
    } finally {
      unsub();
      window.clearInterval(pollTimer);
      setBusy(false);
      setInstallProgress(null);
    }
  }

  return (
    <>
      {dialog}
      <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-base">Install</CardTitle>
        <CardDescription>Choose a jar version and build to install or upgrade.</CardDescription>
      </CardHeader>
      <CardContent>
        {loading ? (
          <div className="flex h-10 items-center text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" />
          </div>
        ) : (
          <>
            {!isInstalled && (
              <p className="mb-4 text-sm text-muted-foreground">
                No jar installed yet for this server.
              </p>
            )}
            {isInstalled && (
              <p className="mb-4 text-sm text-muted-foreground">
                Installed: {installedVer} {installedBuild ? `(build ${installedBuild})` : ''}
              </p>
            )}
            {serverType !== 'vanilla' && isInstalled && (
              <div className="mb-4 flex items-center justify-between gap-3 rounded-xl border border-primary/20 bg-primary/5 p-3 text-xs">
                <div className="flex items-center gap-2 text-muted-foreground">
                  <Sparkles className="h-4 w-4 text-primary shrink-0" />
                  <span>
                    Planning a version upgrade? Check mod compatibility first in the{' '}
                    <strong className="text-foreground">Version Update Helper</strong> under Mods &amp; Plugins.
                  </span>
                </div>
              </div>
            )}
            <form onSubmit={onSubmit} className="space-y-4">
              <div className="grid grid-cols-2 gap-4">
                <div className="space-y-1.5">
                  <Label htmlFor="install-version">Version</Label>
                  <Select
                    id="install-version"
                    value={version}
                    onValueChange={(selectedValue) => {
                      setVersion(selectedValue);
                      setBuild('');
                    }}
                    disabled={versions.length === 0}
                  >
                    {versions.map((v) => (
                      <option key={v.name} value={v.name}>
                        {v.latest ?? v.name}
                      </option>
                    ))}
                  </Select>
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="install-build">Build</Label>
                  {loadingBuilds ? (
                    <div className="flex h-9 items-center text-muted-foreground">
                      <Loader2 className="h-4 w-4 animate-spin" />
                    </div>
                  ) : (
                    <Select
                      id="install-build"
                      value={build}
                      onValueChange={(selectedValue) => setBuild(selectedValue)}
                      disabled={builds.length === 0}
                    >
                      {builds.map((b) => (
                        <option key={b.build} value={b.build}>
                          {b.build}
                        </option>
                      ))}
                    </Select>
                  )}
                </div>
              </div>
              {error && <p className="text-sm text-destructive">{error}</p>}
              {busy && (
                <div className="space-y-2 rounded-xl border border-primary/25 bg-accent/60 p-3.5">
                  {installProgress?.stage_index && installProgress?.stage_total ? (
                    <div className="flex items-center justify-between text-xs text-muted-foreground">
                      <span className="font-semibold text-primary">
                        Stage {installProgress.stage_index} of {installProgress.stage_total}
                      </span>
                      {installProgress.bytes_total && installProgress.bytes_total > 0 ? (
                        <span className="tabular-nums">
                          {((installProgress.bytes_done ?? 0) / (1024 * 1024)).toFixed(1)} MB / {(installProgress.bytes_total / (1024 * 1024)).toFixed(1)} MB
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                  <ProgressBar
                    value={installProgress ? installProgress.percent : null}
                    label={
                      <span className="flex items-center gap-2 font-medium">
                        <Loader2 className="h-4 w-4 animate-spin text-primary shrink-0" />
                        <span>
                          {installProgress?.stage_title ||
                            (isInstalled ? 'Upgrading server jar...' : 'Downloading jar & setting up server...')}
                        </span>
                      </span>
                    }
                    subtext={
                      installProgress?.message ||
                      (installProgress?.bytes_total && installProgress.bytes_total > 0
                        ? `${((installProgress.bytes_done ?? 0) / (1024 * 1024)).toFixed(1)} MB / ${(installProgress.bytes_total / (1024 * 1024)).toFixed(1)} MB`
                        : 'Fetching binaries and configuring server')
                    }
                    showPercent={installProgress != null}
                    size="md"
                  />
                </div>
              )}
              <Button
                type="submit"
                variant="destructive"
                disabled={busy || loadingBuilds || !version || !build}
              >
                {busy ? 'Installing...' : isInstalled ? 'Upgrade' : 'Install'}
              </Button>
            </form>
          </>
        )}
      </CardContent>
      </Card>
    </>
  );
}
