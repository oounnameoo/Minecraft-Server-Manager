import { Loader2 } from 'lucide-react';
import { cn } from '../lib/utils';
import type { ServerState } from '../api/types';
import { Badge } from './ui/badge';

const stateStyle: Record<ServerState, string> = {
  stopped: 'border-border bg-muted text-muted-foreground',
  starting: 'border-amber-500/30 bg-amber-500/12 text-amber-800 dark:text-amber-300',
  running: 'border-emerald-500/30 bg-emerald-500/12 text-emerald-800 dark:text-emerald-300',
  stopping: 'border-amber-500/30 bg-amber-500/12 text-amber-800 dark:text-amber-300',
  error: 'border-destructive/35 bg-destructive/12 text-destructive',
  installing: 'border-sky-500/30 bg-sky-500/12 text-sky-800 dark:text-sky-300',
  building: 'border-sky-500/30 bg-sky-500/12 text-sky-800 dark:text-sky-300',
};

export function StatusBadge({ state, className }: { state: ServerState; className?: string }) {
  const pending = ['installing', 'building', 'starting', 'stopping'].includes(state);
  return (
    <Badge className={cn(stateStyle[state] ?? stateStyle.stopped, 'inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium capitalize', className)}>
      {pending ? <Loader2 className="h-3 w-3 animate-spin" data-testid="status-loader" /> : <span className="h-1.5 w-1.5 rounded-full bg-current" aria-hidden="true" />}
      {state}
    </Badge>
  );
}
