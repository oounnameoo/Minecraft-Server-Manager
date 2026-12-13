import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { createFileRoute } from '@tanstack/react-router';
import { ArrowRightLeft, Check, Copy, Link2, Palette, ShieldCheck } from 'lucide-react';
import { api, ApiError } from '../api/client';
import { AppShell } from '../components/app-shell';
import { RequireAuth } from '../components/require-auth';
import { SettingsTabs } from '../components/settings-tabs';
import { useAuth } from '../lib/auth';
import { useTheme } from '../components/theme-provider';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../components/ui/card';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { Label } from '../components/ui/label';
import { Select } from '../components/ui/select';
import type { ThemeMode } from '../store/theme';

const tabs = [
  { id: 'account', label: 'Account Security', icon: ShieldCheck },
  { id: 'appearance', label: 'Appearance', icon: Palette },
] as const;

type UserSettingsTab = typeof tabs[number]['id'];

export const Route = createFileRoute('/user-settings')({
  validateSearch: (search: Record<string, unknown>): { tab: UserSettingsTab } => ({
    tab: search.tab === 'appearance' ? 'appearance' : 'account',
  }),
  component: UserSettingsRoute,
});

function UserSettingsRoute() {
  const { user, linkStatus, refresh } = useAuth();
  const { tab } = Route.useSearch();
  const navigate = Route.useNavigate();
  const [switching, setSwitching] = useState(false);

  return (
    <RequireAuth>
      <AppShell>
        <div className="page-heading">
          <div>
            <h1 className="page-title">User Settings</h1>
            <p className="page-description">Manage your profile, sign-in security, and appearance preferences.</p>
          </div>
        </div>
        <SettingsTabs
          id="user-settings"
          label="User settings sections"
          tabs={tabs}
          activeTab={tab}
          onTabChange={(next) => void navigate({ search: (previous) => ({ ...previous, tab: next }) })}
        />
        <div id="user-settings-panel" role="tabpanel" aria-labelledby={`user-settings-tab-${tab}`} tabIndex={0}>
          {tab === 'account' ? (
            <div className="space-y-6">
              {linkStatus?.linked && (
                <div className="flex max-w-5xl flex-wrap items-center justify-between gap-3 rounded-xl border border-primary/35 bg-primary/8 p-4">
                  <div className="flex items-start gap-3">
                    <Link2 className="mt-0.5 h-5 w-5 shrink-0 text-primary" />
                    <div>
                      <p className="text-sm font-semibold text-foreground">
                        Linked two-way with {linkStatus.peer_name}
                      </p>
                      <p className="mt-0.5 text-xs text-muted-foreground">
                        Profile, password, and 2FA changes made in either panel sync automatically across both.
                      </p>
                    </div>
                  </div>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={switching}
                    onClick={async () => {
                      setSwitching(true);
                      try {
                        const ticket = await api.createSsoTicket();
                        if (ticket.redirect_url) {
                          window.location.assign(ticket.redirect_url);
                        } else if (linkStatus.peer_url) {
                          window.location.assign(
                            `${linkStatus.peer_url}/?sso=${encodeURIComponent(ticket.token)}`,
                          );
                        }
                      } finally {
                        setSwitching(false);
                      }
                    }}
                  >
                    <ArrowRightLeft className="h-3.5 w-3.5" />
                    {switching ? 'Switching...' : `Switch to ${linkStatus.peer_name}`}
                  </Button>
                </div>
              )}
              <div className="grid max-w-5xl items-start gap-6 xl:grid-cols-2">
                <ProfileCard email={user?.email ?? ''} userId={user?.id ?? ''} onSaved={() => void refresh()} />
                <TOTPCard />
              </div>
            </div>
          ) : (
            <div className="max-w-3xl"><AppearanceCard /></div>
          )}
        </div>
      </AppShell>
    </RequireAuth>
  );
}

function AppearanceCard() {
  const { mode, setMode } = useTheme();

  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-base">Appearance</CardTitle>
        <CardDescription>Choose how the panel looks in this browser.</CardDescription>
      </CardHeader>
      <CardContent className="space-y-2">
        <Label htmlFor="user-theme">Theme</Label>
        <Select id="user-theme" value={mode} onValueChange={(value) => setMode(value as ThemeMode)} aria-describedby="user-theme-description" className="w-full sm:w-64">
          <option value="system">System</option>
          <option value="light">Light</option>
          <option value="dark">Dark</option>
        </Select>
        <p id="user-theme-description" className="text-sm text-muted-foreground">Applies immediately and is saved in this browser. System follows your device’s appearance.</p>
      </CardContent>
    </Card>
  );
}

function errorMessage(e: unknown): string {
  if (e instanceof ApiError) return e.detail || e.message;
  if (e instanceof Error) return e.message;
  return 'Something went wrong';
}

function ProfileCard({ email, userId, onSaved }: { email: string; userId: string; onSaved: () => void }) {
  const [newEmail, setNewEmail] = useState(email);
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    setSaved(false);
    const input: { email?: string; password?: string } = {};
    const trimmed = newEmail.trim();
    if (trimmed && trimmed !== email) input.email = trimmed;
    if (password) input.password = password;
    try {
      if (Object.keys(input).length === 0) {
        setError('Nothing to change.');
        return;
      }
      await api.updateUser(userId, input);
      setPassword('');
      setSaved(true);
      onSaved();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-base">Profile</CardTitle>
        <CardDescription>Update your email address and password.</CardDescription>
      </CardHeader>
      <CardContent>
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="acc-email">Email</Label>
            <Input
              id="acc-email"
              type="email"
              value={newEmail}
              onChange={(e) => setNewEmail(e.target.value)}
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="acc-password">New password (optional)</Label>
            <Input
              id="acc-password"
              type="password"
              autoComplete="new-password"
              value={password}
              placeholder="At least 8 characters"
              onChange={(e) => setPassword(e.target.value)}
            />
          </div>
          {error && <p className="text-sm text-destructive">{error}</p>}
          {saved && <p className="text-sm text-emerald-600">Saved.</p>}
          <Button type="submit" disabled={busy}>
            {busy ? 'Saving…' : 'Save changes'}
          </Button>
        </form>
      </CardContent>
    </Card>
  );
}

function TOTPCard() {
  const { refresh } = useAuth();
  const [enabled, setEnabled] = useState(false);
  const [passwordlessTotp, setPasswordlessTotp] = useState(false);
  const [loading, setLoading] = useState(true);
  const [enrolling, setEnrolling] = useState(false);
  const [secret, setSecret] = useState('');
  const [qrUri, setQrUri] = useState('');
  const [qrSvg, setQrSvg] = useState('');
  const [copiedSecret, setCopiedSecret] = useState(false);
  const [confirmCode, setConfirmCode] = useState('');
  const [disableCode, setDisableCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      const status = await api.totpStatus();
      setEnabled(status.totp_enabled);
      setPasswordlessTotp(Boolean(status.passwordless_totp));
      if (!status.totp_enabled) {
        setSecret('');
        setQrUri('');
        setQrSvg('');
        setConfirmCode('');
      }
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  async function startEnroll() {
    setBusy(true);
    setError(null);
    setSaved(null);
    try {
      const res = await api.totpEnroll();
      setSecret(res.secret);
      setQrUri(res.qr_uri);
      setQrSvg(res.qr_svg ?? '');
      setEnrolling(true);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  }

  async function confirm() {
    setBusy(true);
    setError(null);
    setSaved(null);
    try {
      const res = await api.totpConfirm(confirmCode);
      const pwless = res.passwordless_totp ?? true;
      setEnrolling(false);
      setConfirmCode('');
      setSecret('');
      setQrUri('');
      setQrSvg('');
      setEnabled(true);
      setPasswordlessTotp(pwless);
      setSaved('Two-factor authentication and passwordless 2FA sign-in enabled.');
      void refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  }

  async function disable() {
    setBusy(true);
    setError(null);
    setSaved(null);
    try {
      await api.totpDisable(disableCode);
      setDisableCode('');
      setEnabled(false);
      setPasswordlessTotp(false);
      setSaved('Two-factor authentication disabled.');
      void refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  }

  async function togglePasswordless(nextEnabled: boolean) {
    setBusy(true);
    setError(null);
    setSaved(null);
    try {
      const res = await api.totpSetPasswordless(nextEnabled);
      setPasswordlessTotp(res.passwordless_totp);
      setSaved(
        res.passwordless_totp
          ? 'Passwordless 2FA sign-in enabled.'
          : 'Passwordless 2FA sign-in turned off (password required on sign-in).',
      );
      void refresh();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  }

  if (loading) {
    return (
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-base">Two-Factor Authentication</CardTitle>
        </CardHeader>
        <CardContent>
          <p className="text-sm text-muted-foreground">Loading…</p>
        </CardContent>
      </Card>
    );
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-base flex items-center gap-2">
          <ShieldCheck className="h-4 w-4" />
          Two-Factor Authentication
        </CardTitle>
        <CardDescription>
          Add a time-based one-time password for an extra layer of security.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        {error && <p className="text-sm text-destructive">{error}</p>}
        {saved && <p className="text-sm text-emerald-600">{saved}</p>}

        {enabled && !enrolling ? (
          <div className="space-y-4">
            <div className="inline-flex items-center gap-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1 text-xs font-semibold text-emerald-600 dark:text-emerald-400">
              <ShieldCheck className="h-3.5 w-3.5 shrink-0" />
              <span>2FA Enabled</span>
            </div>

            <div className="flex items-center justify-between gap-4 rounded-md border border-border bg-muted/30 p-3.5">
              <div className="min-w-0">
                <p className="text-sm font-medium">Passwordless Sign-In (2FA Code)</p>
                <p className="mt-0.5 text-xs text-muted-foreground">
                  Allow signing in with email + 6-digit code without typing a password.
                </p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={passwordlessTotp}
                aria-label="Passwordless Sign-In (2FA Code)"
                disabled={busy}
                onClick={() => void togglePasswordless(!passwordlessTotp)}
                className="inline-flex shrink-0 items-center gap-2 cursor-pointer disabled:opacity-50"
              >
                <span
                  className={`text-[11px] font-semibold uppercase ${
                    passwordlessTotp ? 'text-primary' : 'text-muted-foreground'
                  }`}
                >
                  {passwordlessTotp ? 'On' : 'Off'}
                </span>
                <span
                  className={`relative inline-flex h-5 w-9 items-center rounded-full border transition-colors ${
                    passwordlessTotp ? 'border-primary bg-primary' : 'border-border bg-card'
                  }`}
                >
                  <span
                    className={`inline-block h-3.5 w-3.5 rounded-full bg-white shadow-sm transition-transform ${
                      passwordlessTotp ? 'translate-x-4' : 'translate-x-0.5'
                    }`}
                  />
                </span>
              </button>
            </div>

            <div className="space-y-1.5 border-t border-border pt-3">
              <Label htmlFor="totp-disable-code">Current 6-digit code to disable 2FA</Label>
              <Input
                id="totp-disable-code"
                inputMode="numeric"
                autoComplete="one-time-code"
                value={disableCode}
                onChange={(e) => setDisableCode(e.target.value)}
                placeholder="000000"
              />
            </div>
            <Button type="button" variant="destructive" onClick={() => void disable()} disabled={busy}>
              {busy ? 'Working…' : 'Disable 2FA'}
            </Button>
          </div>
        ) : enrolling ? (
          <div className="space-y-4">
            <div className="rounded-md border p-4 space-y-3">
              <p className="text-sm font-medium">Scan this QR code or enter the recovery secret in your authenticator app.</p>
              {qrSvg && (
                <div className="flex justify-center py-1">
                  <div className="rounded-xl border bg-white p-3 shadow-xs">
                    <img
                      src={`data:image/svg+xml;utf8,${encodeURIComponent(qrSvg)}`}
                      alt="Authenticator QR Code"
                      width={192}
                      height={192}
                      className="block h-48 w-48"
                    />
                  </div>
                </div>
              )}
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-muted-foreground">Secret Key</span>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="h-7 px-2 text-xs"
                  onClick={() => {
                    void navigator.clipboard?.writeText(secret);
                    setCopiedSecret(true);
                    window.setTimeout(() => setCopiedSecret(false), 1800);
                  }}
                >
                  {copiedSecret ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                  {copiedSecret ? 'Copied' : 'Copy'}
                </Button>
              </div>
              <p className="font-mono text-sm font-semibold break-all">{secret}</p>
              <details className="text-xs text-muted-foreground">
                <summary className="cursor-pointer select-none">Manual Setup URI</summary>
                <p className="mt-1.5 font-mono text-xs break-all text-muted-foreground">{qrUri}</p>
              </details>
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="totp-confirm-code">Enter the 6-digit code from your app</Label>
              <Input
                id="totp-confirm-code"
                inputMode="numeric"
                autoComplete="one-time-code"
                value={confirmCode}
                onChange={(e) => setConfirmCode(e.target.value)}
                placeholder="000000"
              />
            </div>
            <div className="flex gap-2">
              <Button type="button" onClick={() => void confirm()} disabled={busy}>
                {busy ? 'Working…' : 'Enable 2FA'}
              </Button>
              <Button
                type="button"
                variant="outline"
                onClick={() => {
                  setEnrolling(false);
                  void reload();
                }}
                disabled={busy}
              >
                Cancel
              </Button>
            </div>
          </div>
        ) : (
          <div className="space-y-3">
            <p className="text-sm text-muted-foreground">Two-factor authentication is currently off.</p>
            <Button type="button" onClick={() => void startEnroll()} disabled={busy}>
              {busy ? 'Working…' : 'Set up 2FA'}
            </Button>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
