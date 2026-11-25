import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createScriptedFilesApi } from './mock-files-api.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const MCS_WEB_DIR = path.resolve(__dirname, '../..');

function loadPlaywright() {
  const req = createRequire(import.meta.url);
  const explicit = process.env.PLAYWRIGHT_PATH;
  if (explicit) {
    return req(path.resolve(explicit));
  }
  try {
    return req('playwright');
  } catch (err) {
    const npxRoot = path.join(os.homedir(), '.npm', '_npx');
    if (fs.existsSync(npxRoot)) {
      for (const entry of fs.readdirSync(npxRoot)) {
        const candidate = path.join(npxRoot, entry, 'node_modules', 'playwright');
        if (fs.existsSync(candidate)) {
          return req(candidate);
        }
      }
    }
    throw new Error(
      `Unable to resolve playwright. Set PLAYWRIGHT_PATH or NODE_PATH. Original error: ${err.message}`,
    );
  }
}

function findCachedChromium() {
  if (process.env.CHROMIUM_EXECUTABLE_PATH) {
    return process.env.CHROMIUM_EXECUTABLE_PATH;
  }
  const cacheRoot =
    process.env.PLAYWRIGHT_BROWSERS_PATH || path.join(os.homedir(), '.cache', 'ms-playwright');
  if (!fs.existsSync(cacheRoot)) return undefined;
  const dirs = fs
    .readdirSync(cacheRoot)
    .filter((name) => name.startsWith('chromium-'))
    .sort()
    .reverse();
  for (const dir of dirs) {
    for (const rel of ['chrome-linux64/chrome', 'chrome-linux/chrome']) {
      const candidate = path.join(cacheRoot, dir, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

async function launchChromium(chromium) {
  const explicit = process.env.CHROMIUM_EXECUTABLE_PATH;
  if (explicit) {
    return chromium.launch({ headless: true, executablePath: explicit });
  }
  try {
    return await chromium.launch({ headless: true });
  } catch {
    const discovered = findCachedChromium();
    if (!discovered) {
      throw new Error(
        'Unable to locate Chromium executable. Set CHROMIUM_EXECUTABLE_PATH or PLAYWRIGHT_BROWSERS_PATH.',
      );
    }
    return chromium.launch({ headless: true, executablePath: discovered });
  }
}

export async function startHarness() {
  const mcsReq = createRequire(path.join(MCS_WEB_DIR, 'package.json'));
  const { createServer } = mcsReq('vite');
  const { chromium } = loadPlaywright();

  const viteServer = await createServer({
    configLoader: 'runner',
    cacheDir: `/tmp/mcs-browser-vite-${process.pid}`,
    configFile: path.join(MCS_WEB_DIR, 'vite.config.ts'),
    root: MCS_WEB_DIR,
    logLevel: 'silent',
    server: {
      host: '127.0.0.1',
      port: 0,
      strictPort: false,
    },
  });
  await viteServer.listen();
  const address = viteServer.httpServer.address();
  const port = typeof address === 'object' && address ? address.port : 0;
  if (!port) {
    await viteServer.close();
    throw new Error('Vite test server failed to bind a local port');
  }
  const baseUrl = `http://127.0.0.1:${port}/test/file-manager-browser/fixture/index.html`;

  const browser = await launchChromium(chromium);

  async function openSession(options = {}) {
    const instanceId = options.instanceId || 'test-instance';
    const serverState = options.serverState || 'STOPPED';
    const recoveryNeeded = options.recoveryNeeded ? '1' : '0';
    const stopped = ['STOPPED', 'CRASHED'].includes(serverState) && !options.recoveryNeeded;
    const api = createScriptedFilesApi({
      stopped,
      directories: options.directories,
      texts: options.texts,
      responder: options.responder,
    });

    const context = await browser.newContext({
      viewport: options.viewport || { width: 1280, height: 800 },
    });
    const page = await context.newPage();
    // A full App navigation must not depend on an external stylesheet to complete.
    await page.route(/^https:\/\/fonts\.googleapis\.com\//, route => route.fulfill({ contentType: 'text/css', body: '' }));
    const pageErrors = [];
    const consoleErrors = [];

    page.on('pageerror', (err) => pageErrors.push(err.message));
    page.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });

    await page.route('**/api/instances/*/files**', async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      if (options.onBeforeApi) {
        const custom = await options.onBeforeApi({ req, url, api });
        if (custom) {
          await route.fulfill(custom);
          return;
        }
      }
      const res = api.handleRequest({
        method: req.method(),
        pathname: url.pathname,
        searchParams: url.searchParams,
        bodyText: req.postData() || '',
        headers: req.headers(),
      });
      if (!res) {
        await route.fulfill({ status: 404, body: JSON.stringify({ error: 'not_found', message: 'not mocked' }) });
        return;
      }
      await route.fulfill(res);
    });

    const targetUrl = `${baseUrl}?${new URLSearchParams({
      instanceId,
      serverState,
      recoveryNeeded,
    })}`;
    await page.goto(targetUrl, { waitUntil: 'domcontentloaded' });
    await page.locator('.file-tree-container').waitFor({ state: 'visible', timeout: 10000 });
    await page.locator('.file-tree-row', { hasText: 'server.properties' }).waitFor({ state: 'visible', timeout: 10000 });

    return {
      page,
      context,
      api,
      pageErrors,
      consoleErrors,
      async close() {
        await context.close();
      },
    };
  }

  return {
    baseUrl,
    openSession,
    async close() {
      await browser.close();
      await viteServer.close();
    },
  };
}
