import { useEffect, useRef } from 'react';

type Key = string | number | undefined;

// One waiter per detail reader. Capture the key BEFORE reading: a change that
// arrives while the GET is in flight must cause a trailing read, not be lost.
class AdditionReadGate {
  revision = 0;
  private key: Key;
  private paused: boolean;
  private wake?: () => void;
  private timer?: ReturnType<typeof setTimeout>;

  constructor(key: Key, paused: boolean) { this.key = key; this.paused = paused; }

  update(key: Key, paused: boolean) {
    if (this.key === key && this.paused === paused) return;
    this.key = key;
    this.paused = paused;
    this.revision++;
    clearTimeout(this.timer);
    if (!paused) {
      const read = this.wake;
      this.cancel();
      read?.();
    }
  }

  cancel() {
    this.wake = undefined;
    clearTimeout(this.timer);
    this.timer = undefined;
  }

  deferIfPaused(read: () => void) {
    if (this.paused) { this.cancel(); this.wake = read; }
    return this.paused;
  }

  wait(observed: number, read: () => void, fallbackMs: number | undefined, deadlineMs?: number) {
    this.cancel();
    const wake = () => { this.cancel(); read(); };
    this.wake = wake;
    if (this.paused) return;
    const delay = this.revision !== observed ? 0 : this.key === undefined ? fallbackMs : deadlineMs;
    if (delay !== undefined) this.timer = setTimeout(wake, Math.max(0, delay));
  }
}

export function useAdditionReadGate(key: Key, paused = false) {
  const gate = useRef<AdditionReadGate | null>(null);
  if (!gate.current) gate.current = new AdditionReadGate(key, paused);
  const current = gate.current;
  useEffect(() => { current.update(key, paused); }, [current, key, paused]);
  useEffect(() => () => current.cancel(), [current]);
  return current;
}
