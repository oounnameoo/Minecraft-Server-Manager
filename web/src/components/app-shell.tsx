import { useEffect, useState, type ReactNode } from 'react';
import { Link, useRouterState } from '@tanstack/react-router';
import { Archive, ArrowRightLeft, ArrowUp, ChevronRight, LogOut, Menu, Server, Settings2, Users, X } from 'lucide-react';
import { api } from '../api/client';
import { useAuth, usePermissions } from '../lib/auth';
import { ThemeToggle } from './theme-toggle';
import { Button } from './ui/button';
import { PanelBuildNotice } from './panel-build-notice';
import { VoxelMark } from './voxel-mark';

const destinations = [
  { to: '/dashboard', label: 'Servers', icon: Server, permission: 'servers.view', group: 'Operations' },
  { to: '/backups', label: 'Backups', icon: Archive, permission: 'backups.read', group: 'Operations' },
  { to: '/settings', label: 'App Settings', icon: Settings2, permission: 'settings.manage', group: 'Administration' },
  { to: '/users', label: 'Users', icon: Users, permission: 'users.manage', group: 'Administration' },
] as const;

const userSettings = { to: '/user-settings', label: 'User Settings' } as const;

export function AppShell({ children }: { children: ReactNode }) {
  const { user, linkStatus, logout } = useAuth();
  const can = usePermissions();
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const [menuOpen, setMenuOpen] = useState(false);
  const [switchingPeer, setSwitchingPeer] = useState(false);
  const [showScrollTop, setShowScrollTop] = useState(false);

  useEffect(() => {
    function onScroll() {
      setShowScrollTop(window.scrollY > 280);
    }
    onScroll();
    window.addEventListener('scroll', onScroll, { passive: true });
    return () => window.removeEventListener('scroll', onScroll);
  }, []);

  async function switchToPeer() {
    if (!linkStatus?.linked) return;
    setSwitchingPeer(true);
    try {
      const ticket = await api.createSsoTicket();
      if (ticket.redirect_url) {
        window.location.assign(ticket.redirect_url);
        return;
      }
      if (linkStatus.peer_url) {
        window.location.assign(`${linkStatus.peer_url}/?sso=${encodeURIComponent(ticket.token)}`);
        return;
      }
    } catch {
      if (linkStatus.peer_url) {
        window.location.assign(linkStatus.peer_url);
      }
    } finally {
      setSwitchingPeer(false);
    }
  }
  const isServer = pathname.startsWith('/servers/');
  const current = [...destinations, userSettings].find((item) => item.to === pathname) ?? destinations[0];
  const isPreview = typeof window !== 'undefined' &&
    (window.location.search.includes('mock=true') || window.localStorage?.getItem('mcm-mock') === 'true');

  const visibleDestinations = destinations.filter((item) =>
    item.to === '/settings'
      ? ['settings.manage', 'updates.manage', 'panel.update'].some((permission) => can(permission))
      : can(item.permission),
  );
  const groups = (['Operations', 'Administration'] as const)
    .map((group) => ({ group, items: visibleDestinations.filter((item) => item.group === group) }))
    .filter((section) => section.items.length > 0);

  function navigation(mobile = false) {
    return (
      <nav aria-label={mobile ? 'Mobile navigation' : 'Main navigation'} className="space-y-5">
        {groups.map(({ group, items }) => (
          <div key={group} className="space-y-1">
            <p className="px-3 pb-1 text-xs font-medium text-muted-foreground">
              {group}
            </p>
            {items.map(({ to, label, icon: Icon }) => {
              const active = to === current.to;
              return (
                <Link
                  key={to}
                  to={to}
                  onClick={() => setMenuOpen(false)}
                  aria-current={active ? 'page' : undefined}
                  className={`relative flex items-center gap-3 rounded-lg px-3 py-2.5 text-sm font-medium transition-colors ${
                    active
                      ? 'bg-card text-foreground ring-1 ring-border shadow-[0_1px_2px_rgb(15_23_42/6%)] dark:shadow-none before:absolute before:inset-y-2 before:left-0 before:w-[3px] before:rounded-r-full before:bg-primary'
                      : 'text-muted-foreground hover:bg-card/60 hover:text-foreground'
                  }`}
                >
                  <Icon className={`h-[18px] w-[18px] shrink-0 ${active ? 'text-primary' : 'opacity-80'}`} strokeWidth={1.75} />
                  <span className="min-w-0 truncate">{label}</span>
                </Link>
              );
            })}
          </div>
        ))}
      </nav>
    );
  }

  return (
    <div className="min-h-screen overflow-x-clip bg-background text-foreground">
      <a href="#main-content" className="sr-only fixed left-4 top-4 z-[200] rounded-lg bg-primary px-4 py-3 font-medium text-primary-foreground focus:not-sr-only">
        Skip to content
      </a>

      {/* Persistent Desktop Sidebar */}
      <aside className="fixed inset-y-0 left-0 z-30 hidden w-60 flex-col border-r bg-sidebar lg:flex">
        <div className="border-b border-border/80">
          <Link to="/dashboard" className="flex h-[70px] items-center gap-3 px-5" aria-label="MCM home">
            <VoxelMark className="h-9 w-9" />
            <div className="min-w-0">
              <span className="block text-[15px] font-bold leading-none tracking-tight text-foreground">
                MCM
              </span>
              <span className="mt-1 block truncate text-xs text-muted-foreground">
                Minecraft Server Manager
              </span>
            </div>
          </Link>
        </div>

        <div className="flex-1 overflow-y-auto px-3.5 py-5">
          {navigation()}
          {linkStatus?.linked && (
            <div className="mt-5 border-t border-border/80 pt-4">
              <p className="px-3 pb-1.5 text-xs font-medium text-muted-foreground">Linked Panel</p>
              <button
                type="button"
                disabled={switchingPeer}
                onClick={() => void switchToPeer()}
                className="flex w-full items-center justify-between gap-2 rounded-lg border border-border bg-card/60 px-3 py-2 text-xs font-medium text-foreground transition-colors hover:bg-card cursor-pointer"
                title={`Switch to ${linkStatus.peer_name} with single sign-on`}
              >
                <span className="truncate">
                  {switchingPeer ? 'Switching...' : `Open ${linkStatus.peer_name}`}
                </span>
                <ArrowRightLeft className="h-3.5 w-3.5 shrink-0 text-primary" />
              </button>
            </div>
          )}
        </div>

        <div className="mt-auto border-t border-border/80 p-3.5">
          <Link
            to="/user-settings"
            search={{ tab: 'account' }}
            aria-label="User settings"
            aria-current={current.to === userSettings.to ? 'page' : undefined}
            className={`mb-2 flex min-w-0 items-center gap-2.5 rounded-lg px-2.5 py-2 transition-colors ${
              current.to === userSettings.to ? 'bg-card ring-1 ring-border' : 'hover:bg-card/60'
            }`}
          >
            <span
              className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-primary/25 bg-accent text-xs font-semibold text-accent-foreground"
              aria-hidden="true"
            >
              {user?.email?.[0]?.toUpperCase() ?? 'A'}
            </span>
            <div className="min-w-0 flex-1">
              <p className="truncate text-xs font-semibold text-foreground">User Settings</p>
              <p className="truncate text-[11px] text-muted-foreground" title={user?.email}>
                {user?.email}
              </p>
            </div>
            <ChevronRight className="ml-auto h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          </Link>
          <div className="flex items-center justify-between gap-2 px-1">
            {user?.role && (
              <span className="rounded-md border border-border bg-card px-2 py-0.5 text-[11px] font-medium capitalize text-muted-foreground">
                {user.role}
              </span>
            )}
            <Button variant="ghost" size="sm" onClick={() => void logout()} className="ml-auto h-8 px-2.5 text-xs">
              <LogOut className="h-3.5 w-3.5" />
              Log out
            </Button>
          </div>
        </div>
      </aside>

      {/* Main Column */}
      <div className="flex min-h-screen flex-col lg:pl-60">
        <header className="sticky top-0 z-20 border-b bg-card">
          <div className="mx-auto flex h-14 max-w-[1480px] items-center gap-3 px-4 sm:px-7 lg:px-9">
            <Button
              variant="ghost"
              size="icon"
              className="h-9 w-9 lg:hidden"
              onClick={() => setMenuOpen(!menuOpen)}
              aria-label={menuOpen ? 'Close navigation' : 'Open navigation'}
              aria-expanded={menuOpen}
              aria-controls="mobile-navigation"
            >
              {menuOpen ? <X /> : <Menu />}
            </Button>
            <Link to="/dashboard" className="flex items-center gap-2 text-sm font-bold tracking-tight lg:hidden">
              <VoxelMark className="h-6 w-6" />
              <span>MCM</span>
            </Link>
            <span aria-hidden="true" className="hidden h-4 w-px bg-border sm:inline-block lg:hidden" />
            <div className="hidden min-w-0 items-center text-sm sm:flex">
              <span className="truncate font-semibold text-foreground">
                {isServer ? 'Server management' : current.label}
              </span>
            </div>
            <div className="ml-auto flex items-center gap-2">
              {isPreview && (
                <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-500/35 bg-amber-500/12 px-2.5 py-0.5 text-xs font-medium text-amber-800 dark:text-amber-300">
                  <span className="h-1.5 w-1.5 rounded-full bg-current" aria-hidden="true" />
                  Demo data
                </span>
              )}
              <ThemeToggle />
              <Button variant="ghost" size="icon" className="h-9 w-9 lg:hidden" asChild>
                <Link
                  to="/user-settings"
                  search={{ tab: 'account' }}
                  aria-label="User settings"
                  aria-current={current.to === userSettings.to ? 'page' : undefined}
                  onClick={() => setMenuOpen(false)}
                >
                  <span className="flex h-7 w-7 items-center justify-center rounded-lg border border-primary/25 bg-accent text-xs font-semibold text-accent-foreground">
                    {user?.email?.[0]?.toUpperCase() ?? 'A'}
                  </span>
                </Link>
              </Button>
            </div>
          </div>

          {menuOpen && (
            <div id="mobile-navigation" className="border-t bg-sidebar px-4 py-4 shadow-lg lg:hidden">
              {navigation(true)}
              {linkStatus?.linked && (
                <div className="mt-3 border-t pt-3">
                  <button
                    type="button"
                    disabled={switchingPeer}
                    onClick={() => void switchToPeer()}
                    className="flex w-full items-center justify-between gap-2 rounded-lg border border-border bg-card px-3 py-2 text-xs font-medium text-foreground"
                  >
                    <span className="truncate">
                      {switchingPeer ? 'Switching...' : `Open ${linkStatus.peer_name}`}
                    </span>
                    <ArrowRightLeft className="h-3.5 w-3.5 shrink-0 text-primary" />
                  </button>
                </div>
              )}
              <div className="mt-4 flex min-w-0 items-center justify-between gap-3 border-t pt-3">
                <Link
                  to="/user-settings"
                  search={{ tab: 'account' }}
                  aria-current={current.to === userSettings.to ? 'page' : undefined}
                  onClick={() => setMenuOpen(false)}
                  className="min-w-0 flex-1 rounded-lg px-2.5 py-2 text-sm hover:bg-card/60"
                >
                  <span className="block font-semibold">User Settings</span>
                  <span className="block truncate text-xs text-muted-foreground">{user?.email}</span>
                </Link>
                <Button variant="outline" size="sm" onClick={() => void logout()}>
                  <LogOut className="h-3.5 w-3.5" />
                  Log out
                </Button>
              </div>
            </div>
          )}
        </header>

        <PanelBuildNotice />

        <main
          id="main-content"
          tabIndex={-1}
          className="mx-auto w-full max-w-[1480px] flex-1 px-4 py-6 outline-none sm:px-7 sm:py-8 lg:px-9"
        >
          {children}
        </main>

        <footer className="mx-auto flex w-full max-w-[1480px] flex-wrap items-center justify-between gap-2 border-t border-border/70 px-4 py-4 text-xs text-muted-foreground sm:px-7 lg:px-9">
          <span>Minecraft Server Manager</span>
          <span>Runs servers as native Java processes</span>
        </footer>
      </div>

      {showScrollTop && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => window.scrollTo({ top: 0, behavior: 'smooth' })}
          aria-label="Go to top"
          title="Go to top"
          className="fixed bottom-5 right-5 z-40 h-9 rounded-full border-border bg-card px-3.5 text-xs font-semibold shadow-lg hover:-translate-y-0.5"
        >
          <ArrowUp className="h-3.5 w-3.5 text-primary" />
          <span>Go to top</span>
        </Button>
      )}
    </div>
  );
}
