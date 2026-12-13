import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { ArrowRight, KeyRound, ShieldCheck } from 'lucide-react';
import { useEffect, useState, type FormEvent } from 'react';
import { useAuth } from '../lib/auth';
import { api, ApiError } from '../api/client';
import { AuthScreen } from '../components/auth-screen';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { Label } from '../components/ui/label';

type LoginMethod = 'password' | 'totp';

export const Route = createFileRoute('/login')({
  component: LoginRoute,
});

function LoginRoute() {
  const { status, linkStatus, ssoError, setAuthenticated } = useAuth();
  const navigate = useNavigate();
  const [step, setStep] = useState<'email' | 'method'>('email');
  const [email, setEmail] = useState('');
  const [canPasswordlessTotp, setCanPasswordlessTotp] = useState(false);
  const [selectedMethod, setSelectedMethod] = useState<LoginMethod | null>(null);
  const [password, setPassword] = useState('');
  const [totpRequired, setTotpRequired] = useState(false);
  const [totpCode, setTotpCode] = useState('');
  const [error, setError] = useState<string | null>(ssoError ?? null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (status === 'authenticated') void navigate({ to: '/dashboard', replace: true });
    if (status === 'onboarding') void navigate({ to: '/onboarding', replace: true });
  }, [status, navigate]);

  async function continueWithEmail(e: FormEvent) {
    e.preventDefault();
    const trimmed = email.trim();
    if (!trimmed) return;
    setBusy(true);
    setError(null);
    try {
      const methods = await api
        .loginMethods(trimmed)
        .catch(() => ({ password: true, passwordless_totp: false }));
      setCanPasswordlessTotp(Boolean(methods.passwordless_totp));
      setSelectedMethod(methods.passwordless_totp ? null : 'password');
      setTotpRequired(false);
      setTotpCode('');
      setPassword('');
      setStep('method');
    } finally {
      setBusy(false);
    }
  }

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    if (!selectedMethod) return;
    setBusy(true);
    setError(null);
    try {
      const isTotpOnly = selectedMethod === 'totp';
      const me = await api.login(
        email.trim(),
        isTotpOnly ? '' : password,
        isTotpOnly || totpRequired ? totpCode.trim() : undefined,
      );
      setAuthenticated(me);
      void navigate({ to: '/dashboard', replace: true });
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) {
        void navigate({ to: '/onboarding', replace: true });
        return;
      }
      if (err instanceof ApiError && err.code === 'totp_required') {
        setTotpRequired(true);
        setError('Enter the 6-digit code from your authenticator app.');
        return;
      }
      setError(err instanceof ApiError ? err.detail : 'Failed to sign in');
    } finally {
      setBusy(false);
    }
  }

  return (
    <AuthScreen title="Sign in" subtitle="Log in to manage your Minecraft servers.">
      {step === 'email' ? (
        <form onSubmit={continueWithEmail} className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="email">Email</Label>
            <Input
              id="email"
              type="email"
              required
              autoFocus
              autoComplete="email"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              disabled={busy}
            />
          </div>
          {error && <p className="text-sm text-destructive">{error}</p>}
          <Button type="submit" className="w-full" disabled={busy}>
            <span>{busy ? 'Checking...' : 'Continue'}</span>
            {!busy && <ArrowRight className="h-4 w-4" />}
          </Button>
          {linkStatus?.linked && (
            <p className="rounded-lg border border-border bg-muted/40 p-3 text-xs text-muted-foreground">
              Linked with <strong className="text-foreground">{linkStatus.peer_name}</strong>. Use your shared credentials &amp; 2FA, or switch directly from{' '}
              {linkStatus.peer_url ? (
                <a href={linkStatus.peer_url} className="font-medium text-primary underline">
                  {linkStatus.peer_name}
                </a>
              ) : (
                linkStatus.peer_name
              )}
              .
            </p>
          )}
        </form>
      ) : (
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2 text-xs">
            <span className="truncate font-medium text-foreground">{email.trim()}</span>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setStep('email');
                setSelectedMethod(null);
                setPassword('');
                setTotpCode('');
                setTotpRequired(false);
                setError(null);
              }}
              className="shrink-0 font-semibold text-primary underline cursor-pointer"
            >
              Change
            </button>
          </div>

          {canPasswordlessTotp && (
            <div className="space-y-2">
              <p className="text-xs font-medium text-muted-foreground">Choose sign-in method</p>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    setSelectedMethod('totp');
                    setTotpRequired(false);
                    setError(null);
                  }}
                  className={`flex items-center gap-2 rounded-lg border px-3 py-2.5 text-left text-xs font-medium transition-colors cursor-pointer ${
                    selectedMethod === 'totp'
                      ? 'border-primary bg-primary/10 text-primary'
                      : 'border-border bg-card text-foreground hover:bg-muted/40'
                  }`}
                >
                  <ShieldCheck className="h-4 w-4 shrink-0" />
                  <div className="min-w-0">
                    <div>2FA Code</div>
                    <div className="truncate text-[11px] font-normal text-muted-foreground">
                      Passwordless
                    </div>
                  </div>
                </button>

                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    setSelectedMethod('password');
                    setTotpRequired(false);
                    setTotpCode('');
                    setError(null);
                  }}
                  className={`flex items-center gap-2 rounded-lg border px-3 py-2.5 text-left text-xs font-medium transition-colors cursor-pointer ${
                    selectedMethod === 'password'
                      ? 'border-primary bg-primary/10 text-primary'
                      : 'border-border bg-card text-foreground hover:bg-muted/40'
                  }`}
                >
                  <KeyRound className="h-4 w-4 shrink-0" />
                  <div className="min-w-0">
                    <div>Password</div>
                    <div className="truncate text-[11px] font-normal text-muted-foreground">
                      Standard login
                    </div>
                  </div>
                </button>
              </div>
            </div>
          )}

          {selectedMethod === 'password' && (
            <div className="space-y-1.5">
              <Label htmlFor="password">Password</Label>
              <Input
                id="password"
                type="password"
                required
                autoFocus
                autoComplete="current-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                disabled={busy}
              />
            </div>
          )}

          {(selectedMethod === 'totp' || (selectedMethod === 'password' && totpRequired)) && (
            <div className="space-y-1.5">
              <Label htmlFor="totp-code">Authenticator code</Label>
              <Input
                id="totp-code"
                type="text"
                inputMode="numeric"
                autoComplete="one-time-code"
                autoFocus
                placeholder="123456"
                required
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                disabled={busy}
              />
            </div>
          )}

          {error && <p className="text-sm text-destructive">{error}</p>}

          {selectedMethod && (
            <Button type="submit" className="w-full" disabled={busy}>
              {busy ? 'Signing in...' : 'Sign in'}
            </Button>
          )}
        </form>
      )}
    </AuthScreen>
  );
}
