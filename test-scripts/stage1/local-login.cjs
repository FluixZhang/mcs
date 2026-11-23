// Test-only clients must explicitly target a fixture; never borrow a browser session.
async function login(origin) {
  const { MCS_TEST_USERNAME: username, MCS_TEST_PASSWORD: password } = process.env;
  if (!username || !password) throw Error('Set MCS_TEST_USERNAME and MCS_TEST_PASSWORD for the fixture account');
  const response = await fetch(origin + '/api/auth/login', {
    method: 'POST', redirect: 'error',
    headers: { Origin: origin, 'X-MCS-Request': '1', 'Content-Type': 'application/json' },
    body: JSON.stringify({ username, password }),
  });
  if (response.status !== 200) throw Error(`Fixture login failed: HTTP ${response.status}`);
  const match = /^mcs_session=([^;]+)/.exec(response.headers.get('set-cookie') || '');
  if (!match) throw Error('Fixture login did not issue mcs_session');
  return { name: 'mcs_session', value: match[1], url: origin, httpOnly: true,
    sameSite: 'Strict', secure: new URL(origin).protocol === 'https:' };
}
function testOrigin() {
  if (!process.env.MCS_URL) throw Error('Set MCS_URL to the disposable fixture origin');
  return new URL(process.env.MCS_URL).origin;
}
module.exports = { login, testOrigin };
