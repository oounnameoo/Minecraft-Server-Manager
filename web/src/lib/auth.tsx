import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { api, ApiError } from '../api/client';
import type { Me, PanelLinkStatus } from '../api/types';

export type AuthStatus = 'loading' | 'onboarding' | 'unauthenticated' | 'authenticated';

interface AuthContextValue {
  status: AuthStatus;
  user: Me | null;
  linkStatus?: PanelLinkStatus | null;
  ssoError?: string | null;
  refresh: () => Promise<void>;
  logout: () => Promise<void>;
  setAuthenticated: (user: Me) => void;
}

export const AuthContext = createContext<AuthContextValue | null>(null);

export function AuthProvider({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<AuthStatus>('loading');
  const [user, setUser] = useState<Me | null>(null);
  const [linkStatus, setLinkStatus] = useState<PanelLinkStatus | null>(null);
  const [ssoError, setSsoError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const linkPromise = api.linkStatus().catch(() => null);
    if (typeof window !== 'undefined') {
      const params = new URLSearchParams(window.location.search);
      const ssoToken = params.get('sso');
      if (ssoToken) {
        params.delete('sso');
        const qs = params.toString();
        const nextUrl = `${window.location.pathname}${qs ? `?${qs}` : ''}${window.location.hash}`;
        window.history.replaceState({}, '', nextUrl);
        try {
          const [me, link] = await Promise.all([api.exchangeSsoToken(ssoToken), linkPromise]);
          setLinkStatus(link);
          setUser(me);
          setSsoError(null);
          setStatus('authenticated');
          return;
        } catch (err) {
          setSsoError(
            err instanceof ApiError
              ? err.detail
              : 'Single sign-on link was invalid or expired. Please sign in again.',
          );
        }
      }
    }

    try {
      const [me, link] = await Promise.all([api.me(), linkPromise]);
      setLinkStatus(link);
      setUser(me);
      setStatus('authenticated');
      return;
    } catch {
      setLinkStatus(await linkPromise);
      setUser(null);
    }

    // No valid session. If the instance still needs its first admin account,
    // route straight to onboarding so a fresh install never dead-ends on login.
    // A set-up instance is never sent here, so this only fires the first time.
    try {
      const onboard = await api.onboardingStatus();
      if (onboard.onboarding_required) {
        setStatus('onboarding');
        return;
      }
    } catch {
      /* endpoint unavailable; fall through to unauthenticated */
    }
    setStatus('unauthenticated');
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    if (status !== 'authenticated') return;
    const update = async () => {
      if (document.hidden) return;
      try { setUser(await api.me()); }
      catch (error) { if (error instanceof ApiError && error.status === 401) await refresh(); }
    };
    const timer = setInterval(update, 60000);
    window.addEventListener('focus', update);
    return () => { clearInterval(timer); window.removeEventListener('focus', update); };
  }, [status, refresh]);

  const logout = useCallback(async () => {
    try {
      await api.logout();
    } catch {
      /* ignore logout errors */
    }
    setUser(null);
    setStatus('unauthenticated');
  }, []);

  const setAuthenticated = useCallback((me: Me) => {
    setUser(me);
    setSsoError(null);
    setStatus('authenticated');
  }, []);

  const value = useMemo(
    () => ({ status, user, linkStatus, ssoError, refresh, logout, setAuthenticated }),
    [status, user, linkStatus, ssoError, refresh, logout, setAuthenticated],
  );

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth must be used within an AuthProvider');
  return ctx;
}

// Client checks control presentation; the API independently authorizes every request.
export function can(user: Me | null | undefined, permission: string, serverId?: string): boolean {
  if (!user || user.disabled || !user.role) return false;
  const has = (value: string) => user.role === 'administrator' || !!user.permissions?.includes(value);
  if (!has(permission)) return false;
  if (serverId && (!has('servers.view') || !(user.role === 'administrator' || user.all_servers || user.server_ids?.includes(serverId)))) return false;
  if (permission === 'servers.copy' && (!has('servers.create') || !has('files.read') || !(user.role === 'administrator' || user.all_servers))) return false;
  return true;
}

export function usePermissions() {
  const context = useContext(AuthContext);
  return useCallback((permission: string, serverId?: string) => can(context?.user, permission, serverId), [context?.user]);
}
