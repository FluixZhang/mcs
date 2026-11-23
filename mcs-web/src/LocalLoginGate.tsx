import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { Blocks, LogIn } from 'lucide-react';
import App from './App';

type Access = 'checking' | 'unavailable' | 'login' | 'workspace';

async function hasActor(response: Response) {
  if (!response.ok) return false;
  const actor = await response.json();
  return typeof actor?.sub === 'string' && !!actor.sub && typeof actor.username === 'string' && !!actor.username;
}

export function LocalLoginGate() {
  const [access, setAccess] = useState<Access>('checking');
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const signedOut = useCallback(() => { setError(''); setAccess('login'); }, []);

  useEffect(() => {
    const controller = new AbortController();
    async function check() {
      try {
        const response = await fetch('/api/auth/me', { credentials: 'same-origin', cache: 'no-store', signal: controller.signal });
        const next = response.status === 401 ? 'login' : await hasActor(response) ? 'workspace' : 'unavailable';
        if (!controller.signal.aborted) setAccess(next);
      } catch {
        if (!controller.signal.aborted) setAccess('unavailable');
      }
    }
    void check();
    return () => controller.abort();
  }, [attempt]);

  async function login(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const fields = new FormData(event.currentTarget);
    setBusy(true); setError('');
    try {
      const response = await fetch('/api/auth/login', {
        method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' },
        body: JSON.stringify({ username: fields.get('username'), password: fields.get('password') }),
      });
      if (await hasActor(response)) setAccess('workspace');
      else setError(response.status === 401 ? '用户名或密码不正确。' : '登录失败，请稍后重试。');
    } catch { setError('无法连接到面板，请检查连接后重试。'); }
    finally { setBusy(false); }
  }

  if (access === 'workspace') return <App onSignedOut={signedOut} />;
  return <main className="min-h-dvh grid place-items-center p-4 text-[#e8ece1]">
    <section className="mc-panel w-full max-w-sm p-6" aria-labelledby="login-title">
      <div className="flex items-center gap-2 text-[#87cf69] font-pixel"><Blocks aria-hidden="true" /> MCS</div>
      <h1 id="login-title" className="mt-4 mb-1 text-xl font-bold">登录服务器控制面板</h1>
      {access === 'checking' ? <p role="status">正在检查登录状态…</p> : access === 'unavailable' ? <>
        <p role="alert" className="my-4">暂时无法确认登录状态。</p>
        <button type="button" className="mc-btn mc-btn-gray" onClick={() => { setAccess('checking'); setAttempt(n => n + 1); }}>重试</button>
      </> : <form onSubmit={login} className="mt-5 grid gap-4">
        <label className="grid gap-1 text-sm">用户名<input required name="username" autoComplete="username" className="mc-input" /></label>
        <label className="grid gap-1 text-sm">密码<input required name="password" type="password" autoComplete="current-password" className="mc-input" /></label>
        {error && <p role="alert" className="text-sm text-[#ff9696]">{error}</p>}
        <button type="submit" disabled={busy} className="mc-btn mc-btn-green"><LogIn size={16} />{busy ? '登录中…' : '登录'}</button>
      </form>}
    </section>
  </main>;
}
