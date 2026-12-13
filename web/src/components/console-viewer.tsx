import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type KeyboardEvent } from 'react';
import {
  ArrowDownToLine,
  Check,
  Copy,
  Eraser,
  Search,
  Send,
  Terminal,
  X,
} from 'lucide-react';
import { api, ApiError } from '../api/client';
import type { ConsoleLine } from '../api/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Card, CardContent, CardHeader, CardTitle } from './ui/card';
import { Input } from './ui/input';

const AUTO_SCROLL_THRESHOLD_PX = 24;

const QUICK_COMMANDS = ['list', 'tps', 'status', 'help', 'save-all'];

type LogLevelFilter = 'all' | 'warn' | 'error';

function classifyLevel(line: ConsoleLine): 'error' | 'warn' | 'info' {
  const explicit = line.level?.toUpperCase();
  if (explicit === 'ERROR' || explicit === 'FATAL') return 'error';
  if (explicit === 'WARN' || explicit === 'WARNING') return 'warn';
  const msg = line.message ?? '';
  if (/\/(ERROR|FATAL)\]|\[(ERROR|FATAL)\]/i.test(msg)) return 'error';
  if (/\/WARN(ING)?\]|\[WARN(ING)?\]/i.test(msg)) return 'warn';
  return 'info';
}

const MC_LOG_PREFIX = /^(\[[\d:.]+\]\s*)?(\[[^\]/]+\/(?:INFO|WARN|WARNING|ERROR|FATAL)\]:?\s*)/i;

export function ConsoleViewer({ serverId, running, canSend = true }: { serverId: string; running?: boolean; canSend?: boolean }) {
  const [lines, setLines] = useState<ConsoleLine[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [command, setCommand] = useState('');
  const [sending, setSending] = useState(false);
  const [filter, setFilter] = useState('');
  const [levelFilter, setLevelFilter] = useState<LogLevelFilter>('all');
  const [autoScrollLocked, setAutoScrollLocked] = useState(false);
  const [copiedLogs, setCopiedLogs] = useState(false);
  const [history, setHistory] = useState<string[]>([]);
  const [historyIdx, setHistoryIdx] = useState<number>(-1);

  const scrollRef = useRef<HTMLDivElement>(null);
  const shouldAutoScrollRef = useRef(true);

  const activeStreamRef = useRef<{ close: () => void; serverId: string } | null>(null);
  const prevRunningRef = useRef<boolean | undefined>(undefined);

  useEffect(() => {
    const wasRunning = prevRunningRef.current;
    prevRunningRef.current = running;

    const isFirstMount = wasRunning === undefined;
    const serverChanged = activeStreamRef.current?.serverId !== serverId;
    const startedRunning = !isFirstMount && !wasRunning && !!running;

    if (serverChanged) {
      setLines([]);
      if (activeStreamRef.current) {
        activeStreamRef.current.close();
        activeStreamRef.current = null;
      }
    }

    if (isFirstMount || serverChanged || startedRunning) {
      if (activeStreamRef.current) {
        activeStreamRef.current.close();
        activeStreamRef.current = null;
      }

      const close = api.openConsoleStream(serverId, (line) => {
        setLines((prev) => {
          const next = [...prev, line];
          return next.slice(-1000);
        });
        setError(null);
      });

      activeStreamRef.current = { close, serverId };
    }
  }, [serverId, running]);

  useEffect(() => {
    return () => {
      if (activeStreamRef.current) {
        activeStreamRef.current.close();
        activeStreamRef.current = null;
      }
    };
  }, []);

  useLayoutEffect(() => {
    const consoleElement = scrollRef.current;
    if (consoleElement && shouldAutoScrollRef.current && !autoScrollLocked) {
      consoleElement.scrollTop = consoleElement.scrollHeight;
    }
  }, [lines, autoScrollLocked]);

  function handleConsoleScroll() {
    const consoleElement = scrollRef.current;
    if (!consoleElement) return;

    const distanceFromBottom =
      consoleElement.scrollHeight - consoleElement.clientHeight - consoleElement.scrollTop;
    shouldAutoScrollRef.current = distanceFromBottom <= AUTO_SCROLL_THRESHOLD_PX;
  }

  const levelCounts = useMemo(() => {
    let warn = 0;
    let err = 0;
    for (const line of lines) {
      const lvl = classifyLevel(line);
      if (lvl === 'warn') warn++;
      else if (lvl === 'error') err++;
    }
    return { warn, error: err };
  }, [lines]);

  const filteredLines = useMemo(() => {
    const query = filter.trim().toLowerCase();
    return lines.filter((line) => {
      if (levelFilter !== 'all' && classifyLevel(line) !== levelFilter) return false;
      if (!query) return true;
      return (
        (line.message && line.message.toLowerCase().includes(query)) ||
        (line.timestamp && line.timestamp.toLowerCase().includes(query))
      );
    });
  }, [lines, filter, levelFilter]);

  function copyVisibleLogs() {
    if (filteredLines.length === 0 || typeof navigator === 'undefined' || !navigator.clipboard) return;
    const text = filteredLines
      .map((line) => (line.timestamp ? `${line.timestamp} ${line.message}` : line.message))
      .join('\n');
    void navigator.clipboard.writeText(text);
    setCopiedLogs(true);
    setTimeout(() => setCopiedLogs(false), 1800);
  }

  async function sendCommand(cmdToSend?: string, e?: FormEvent) {
    e?.preventDefault();
    const text = (cmdToSend ?? command).trim();
    if (!text || sending || !canSend) return;
    setSending(true);
    try {
      await api.consoleCommand(serverId, text);
      setHistory((prev) => [text, ...prev.filter((c) => c !== text)].slice(0, 50));
      setHistoryIdx(-1);
      setCommand('');
      setError(null);
    } catch (err) {
      setError(err instanceof ApiError ? err.detail : 'Could not send the command');
    } finally {
      setSending(false);
    }
  }

  function handleKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'ArrowUp') {
      if (history.length === 0) return;
      e.preventDefault();
      const nextIdx = Math.min(historyIdx + 1, history.length - 1);
      setHistoryIdx(nextIdx);
      setCommand(history[nextIdx] ?? '');
    } else if (e.key === 'ArrowDown') {
      if (history.length === 0) return;
      e.preventDefault();
      const nextIdx = historyIdx - 1;
      if (nextIdx < 0) {
        setHistoryIdx(-1);
        setCommand('');
      } else {
        setHistoryIdx(nextIdx);
        setCommand(history[nextIdx] ?? '');
      }
    }
  }

  function renderMessage(message: string, level: 'error' | 'warn' | 'info') {
    const match = MC_LOG_PREFIX.exec(message);
    const bodyClass =
      level === 'error'
        ? 'text-rose-300'
        : level === 'warn'
          ? 'text-amber-200'
          : 'text-[#dce5ec]';
    if (!match) return <span className={bodyClass}>{message}</span>;
    const [, timePart, sourcePart] = match;
    const rest = message.slice(match[0].length);
    const sourceClass =
      level === 'error'
        ? 'text-rose-400 font-semibold'
        : level === 'warn'
          ? 'text-amber-400 font-semibold'
          : 'text-sky-400/80';
    return (
      <>
        {timePart && <span className="text-slate-500">{timePart}</span>}
        <span className={sourceClass}>{sourcePart}</span>
        <span className={bodyClass}>{rest}</span>
      </>
    );
  }

  return (
    <Card className="flex flex-col overflow-hidden">
      <CardHeader className="flex flex-row flex-wrap items-center justify-between gap-3 border-b bg-card px-4 py-3 sm:px-5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="flex h-7 w-7 items-center justify-center rounded-lg border bg-muted text-primary">
            <Terminal className="h-3.5 w-3.5" />
          </span>
          <CardTitle className="text-sm font-semibold sm:text-base">Server console</CardTitle>
          <span
            className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium ${
              running
                ? 'border-emerald-500/30 bg-emerald-500/12 text-emerald-700 dark:text-emerald-300'
                : 'border-border bg-muted text-muted-foreground'
            }`}
          >
            <span className={`h-1.5 w-1.5 rounded-full ${running ? 'bg-emerald-500' : 'bg-muted-foreground/50'}`} aria-hidden="true" />
            {running ? 'Live' : 'Offline'}
          </span>
          <Badge variant="outline" className="text-xs font-normal tabular-nums text-muted-foreground">
            {lines.length} lines
          </Badge>
        </div>

        <div className="flex w-full flex-wrap items-center gap-2 lg:w-auto lg:justify-end">
          {/* Level filter pills */}
          <div className="inline-flex items-center gap-0.5 rounded-lg border bg-muted p-0.5" role="group" aria-label="Filter by log level">
            {([
              { id: 'all', label: 'All', count: null },
              { id: 'warn', label: 'Warn', count: levelCounts.warn },
              { id: 'error', label: 'Error', count: levelCounts.error },
            ] as const).map((item) => (
              <button
                key={item.id}
                type="button"
                aria-pressed={levelFilter === item.id}
                onClick={() => setLevelFilter(item.id)}
                className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-xs font-medium transition-colors ${
                  levelFilter === item.id
                    ? item.id === 'error'
                      ? 'bg-destructive/15 text-destructive'
                      : item.id === 'warn'
                        ? 'bg-amber-500/15 text-amber-800 dark:text-amber-300'
                        : 'bg-card text-foreground shadow-[0_1px_2px_rgb(15_23_42/8%)] dark:shadow-none ring-1 ring-border'
                    : 'text-muted-foreground hover:bg-card/60 hover:text-foreground'
                }`}
              >
                <span>{item.label}</span>
                {item.count !== null && item.count > 0 && (
                  <span className="text-[11px] tabular-nums opacity-85">{item.count}</span>
                )}
              </button>
            ))}
          </div>

          {/* Filter logs input */}
          <div className="relative min-w-[10rem] flex-1 sm:w-52 sm:flex-none">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-muted-foreground" />
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              aria-label="Search console logs"
              placeholder="Search logs…"
              className="h-8 w-full rounded-lg border border-input bg-card pl-8 pr-7 text-xs text-foreground placeholder:text-muted-foreground focus:border-primary focus:outline-none focus:ring-2 focus:ring-ring/25"
            />
            {filter && (
              <button
                type="button"
                onClick={() => setFilter('')}
                className="absolute right-1.5 top-1.5 rounded p-0.5 text-muted-foreground hover:text-foreground"
                aria-label="Clear filter"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            )}
          </div>

          {/* Auto-scroll toggle */}
          <Button
            variant={autoScrollLocked ? 'secondary' : 'outline'}
            size="sm"
            className={`h-8 gap-1.5 px-2.5 text-xs ${!autoScrollLocked ? 'border-primary/35 text-foreground' : ''}`}
            onClick={() => setAutoScrollLocked((prev) => !prev)}
            aria-label={autoScrollLocked ? 'Resume auto-scroll' : 'Pause auto-scroll'}
            aria-pressed={!autoScrollLocked}
            title={autoScrollLocked ? 'Auto-scroll is paused' : 'Auto-scroll is enabled'}
          >
            <ArrowDownToLine className={`h-3.5 w-3.5 ${!autoScrollLocked ? 'text-primary' : ''}`} />
            <span className="hidden sm:inline">{autoScrollLocked ? 'Paused' : 'Auto-scroll'}</span>
          </Button>

          {/* Copy visible output */}
          <Button
            variant="outline"
            size="sm"
            className="h-8 gap-1.5 px-2.5 text-xs"
            disabled={filteredLines.length === 0}
            onClick={copyVisibleLogs}
            title="Copy visible log lines"
            aria-label="Copy console logs"
          >
            {copiedLogs ? <Check className="h-3.5 w-3.5 text-emerald-500" /> : <Copy className="h-3.5 w-3.5" />}
            <span className="hidden sm:inline">{copiedLogs ? 'Copied' : 'Copy'}</span>
          </Button>

          {/* Clear display */}
          <Button
            variant="outline"
            size="sm"
            className="h-8 gap-1.5 px-2.5 text-xs"
            onClick={() => setLines([])}
            title="Clear buffer in browser"
            aria-label="Clear console display"
          >
            <Eraser className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Clear</span>
          </Button>
        </div>
      </CardHeader>

      <CardContent className="space-y-3 p-3.5 sm:p-4">
        <div
          ref={scrollRef}
          onScroll={handleConsoleScroll}
          role="log"
          aria-live="off"
          aria-label="Console output"
          className="console-output h-[380px] min-h-[320px] overflow-y-auto rounded-lg border border-border/80 px-3.5 py-3 font-mono text-[12px] leading-6 sm:h-[460px]"
        >
          {filteredLines.length === 0 && !error ? (
            <div className="flex h-full flex-col items-center justify-center gap-1.5 text-center text-slate-400">
              <Terminal className="h-6 w-6 opacity-40" />
              <p className="text-xs">
                {filter || levelFilter !== 'all'
                  ? `No log lines matching ${filter ? `"${filter}"` : levelFilter}`
                  : running
                    ? 'Waiting for server logs…'
                    : 'Server is offline. Start it to stream live output.'}
              </p>
            </div>
          ) : (
            filteredLines.map((line, i) => {
              const level = classifyLevel(line);
              const rowTone =
                level === 'error'
                  ? 'border-l-2 border-rose-500/70 bg-rose-500/10 pl-2'
                  : level === 'warn'
                    ? 'border-l-2 border-amber-400/70 bg-amber-500/8 pl-2'
                    : 'pl-2.5 hover:bg-white/[0.03]';
              return (
                <div key={`${line.timestamp}-${i}`} className={`whitespace-pre-wrap break-words rounded-r-[3px] pr-1.5 ${rowTone}`}>
                  {line.timestamp && (
                    <span className="mr-2 select-none text-[11px] tabular-nums text-emerald-400/60">
                      {line.timestamp}
                    </span>
                  )}
                  {renderMessage(line.message, level)}
                </div>
              );
            })
          )}
          {error && <p role="alert" className="mt-2 rounded bg-rose-500/15 px-2.5 py-1.5 text-xs font-medium text-rose-300">{error}</p>}
        </div>

        {/* Quick command buttons */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="mr-1 text-xs font-medium text-muted-foreground">Quick commands</span>
            {QUICK_COMMANDS.map((qc) => (
              <Button
                key={qc}
                type="button"
                variant="outline"
                size="sm"
                className="h-7 rounded-lg bg-card px-2.5 font-mono text-xs text-muted-foreground hover:border-primary/40 hover:text-foreground"
                disabled={!canSend || !running || sending}
                onClick={() => void sendCommand(qc)}
              >
                /{qc}
              </Button>
            ))}
          </div>
          {(filter || levelFilter !== 'all') && (
            <span className="text-xs tabular-nums text-muted-foreground">
              Showing {filteredLines.length} of {lines.length} lines
            </span>
          )}
        </div>

        {/* Command form */}
        <form onSubmit={(e) => void sendCommand(undefined, e)} className="flex gap-2">
          <div className="relative flex-1">
            <span
              aria-hidden="true"
              className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 font-mono text-sm font-bold text-primary/80"
            >
              &gt;
            </span>
            <Input
              value={command}
              onChange={(e) => setCommand(e.target.value)}
              onKeyDown={handleKeyDown}
              placeholder={
                !canSend
                  ? 'You have read-only console access'
                  : running
                    ? 'Enter command (e.g. say Hello, list) — Up/Down for history'
                    : 'Start the server to send commands'
              }
              disabled={!canSend || !running || sending}
              aria-label="Console command"
              className="bg-card pl-7 font-mono text-xs sm:text-sm"
            />
          </div>
          <Button
            type="submit"
            size="default"
            className="shrink-0 gap-1.5 px-4"
            disabled={!canSend || !running || sending || command.trim() === ''}
            aria-label="Send command"
          >
            <Send className="h-4 w-4" />
            <span className="hidden sm:inline">Send</span>
          </Button>
        </form>
      </CardContent>
    </Card>
  );
}
