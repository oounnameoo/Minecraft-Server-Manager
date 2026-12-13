import { cn } from '../lib/utils';

/** Clean isometric block mark grounded in Minecraft's visual language. */
export function VoxelMark({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 32 32"
      aria-hidden="true"
      className={cn('h-8 w-8 shrink-0', className)}
    >
      <rect width="32" height="32" rx="9" fill="#1f6e4a" />
      <polygon points="16,6.5 24.5,11.4 16,16.3 7.5,11.4" fill="#e4f9ee" />
      <polygon points="7.5,11.4 16,16.3 16,25.5 7.5,20.6" fill="#84ddae" />
      <polygon points="24.5,11.4 16,16.3 16,25.5 24.5,20.6" fill="#3ca871" />
    </svg>
  );
}
