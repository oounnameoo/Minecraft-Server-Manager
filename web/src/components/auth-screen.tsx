import type { ReactNode } from 'react';
import { Archive, ShieldCheck, Terminal } from 'lucide-react';
import { ThemeToggle } from './theme-toggle';
import { VoxelMark } from './voxel-mark';

const HIGHLIGHTS = [
  { icon: Terminal, label: 'Live console', detail: 'Watch server logs in real time, filter warnings, and run commands.' },
  { icon: Archive, label: 'Backups and zip exports', detail: 'Restore world snapshots and download selected folders directly.' },
  { icon: ShieldCheck, label: 'Scoped team access', detail: 'Assign per-server permissions with session controls and 2FA.' },
] as const;

export function AuthScreen({ title, subtitle, children }: { title: string; subtitle: string; children: ReactNode }) {
  return (
    <div className="grid min-h-screen bg-background text-foreground lg:grid-cols-[1.02fr_1.08fr]">
      <aside className="hidden flex-col justify-between border-r border-[#213b30] bg-[#142720] p-12 text-[#f0f5f2] lg:flex xl:p-16">
        <div className="flex items-center gap-3">
          <VoxelMark className="h-10 w-10" />
          <div>
            <span className="block text-lg font-bold leading-none tracking-tight text-white">
              MCM
            </span>
            <span className="mt-1 block text-xs text-[#a5bbb0]">Minecraft Server Manager</span>
          </div>
        </div>

        <div className="max-w-md space-y-8 py-12">
          <div>
            <h2 className="text-3xl font-semibold leading-[1.18] tracking-tight text-white xl:text-4xl">
              Manage every Minecraft world in one place.
            </h2>
            <p className="mt-4 text-sm leading-6 text-[#b2c7bc]">
              Self-hosted Minecraft server management for x86_64 and arm64 Linux hosts.
            </p>
          </div>
          <ul className="space-y-4 border-t border-[#244236] pt-6">
            {HIGHLIGHTS.map(({ icon: Icon, label, detail }) => (
              <li key={label} className="flex items-start gap-3">
                <span className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-[#34644f] bg-[#1d3a2e] text-[#6fe0a4]">
                  <Icon className="h-4 w-4" strokeWidth={1.75} />
                </span>
                <div>
                  <p className="text-sm font-medium text-white">{label}</p>
                  <p className="mt-0.5 text-xs leading-5 text-[#a5bbb0]">{detail}</p>
                </div>
              </li>
            ))}
          </ul>
        </div>

        <p className="text-xs text-[#89a396]">Minecraft Server Manager</p>
      </aside>

      <div className="relative flex flex-col items-center justify-center px-5 py-16 sm:px-10">
        <div className="absolute right-4 top-4 sm:right-6 sm:top-6"><ThemeToggle /></div>
        <div className="w-full max-w-sm rounded-2xl border bg-card p-6 shadow-[0_12px_36px_rgb(15_23_42/8%)] dark:shadow-[0_16px_44px_rgb(0_0_0/32%)] sm:p-8">
          <div className="mb-7 flex items-center gap-2.5 lg:hidden">
            <VoxelMark className="h-8 w-8" />
            <span className="text-base font-bold tracking-tight">MCM</span>
          </div>
          <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
          <p className="mt-2 text-sm leading-6 text-muted-foreground">{subtitle}</p>
          <div className="mt-7">{children}</div>
          <p className="mt-7 border-t pt-5 text-xs leading-5 text-muted-foreground">Minecraft Server Manager</p>
        </div>
      </div>
    </div>
  );
}
