// written by bitx: HTTPS requests of Node's `https` module through the proxy bitx was given (HTTPS_PROXY and its
// kin, or `bitx config set https_proxy`/`proxy`), for the Node processes bitx starts - Bit's runtime above all, whose
// scope requests (remote resolution, object fetches from bit.cloud) pass an agent of their own and never read the
// proxy environment variables. BITX_HTTPS_PROXY: the proxy (http:// or https://, credentials in its URL sent as
// Proxy-Authorization on CONNECT); BITX_NO_PROXY: hosts that go direct (comma-separated: `example.com` matches it
// and its subdomains, `*` every host, `host:port` that port only, `10.*` a prefix); loopback always goes direct.
// A request whose agent is a proxy agent already (Bit's own when its config names a proxy), or that brings its
// own connection (`socketPath`, `createConnection`), is left as it is.
//
// Bit's engine only: the process bitx starts takes the settings out of its environment, so the processes it starts
// in turn - the user's apps, their dev servers - don't get them (bitx doesn't pass them to the apps it starts itself
// either). BITX_NODE_PROXY=all keeps them, for every Node process under bitx. What the engine's process asks itself
// - an app type that serves in-process - goes through the proxy.
'use strict';
(() => {
  const https = require('https');
  const env = process.env;
  const url = env.BITX_HTTPS_PROXY;
  const source = env.BITX_HTTPS_PROXY_SOURCE || 'HTTPS_PROXY';
  const noProxyList = env.BITX_NO_PROXY || '';
  if (url && String(env.BITX_NODE_PROXY || '').toLowerCase() !== 'all') {
    delete env.BITX_HTTPS_PROXY;
    delete env.BITX_HTTPS_PROXY_SOURCE;
    delete env.BITX_NO_PROXY;
  }
  if (!url || https.request.bitxProxy) return;
  let proxy;
  try {
    proxy = new URL(url);
  } catch {
    return;
  }
  if (proxy.protocol !== 'http:' && proxy.protocol !== 'https:') return;
  // (for bitx's harness: the hint on a failed request names the settings - no credentials)
  Object.defineProperty(process, Symbol.for('bitx.httpsProxy'), { value: { source, noProxy: noProxyList } });
  const http = require('http');
  const net = require('net');
  const tls = require('tls');

  const proxyHost = proxy.hostname.replace(/^\[|\]$/g, '');
  const proxyPort = Number(proxy.port) || (proxy.protocol === 'https:' ? 443 : 80);
  // (never its credentials in a message)
  const shown = `${proxy.protocol}//${proxy.username ? '***@' : ''}${proxy.host}`;
  const decode = (s) => {
    try {
      return decodeURIComponent(s);
    } catch {
      return s;
    }
  };
  const auth = proxy.username || proxy.password ? `Basic ${Buffer.from(`${decode(proxy.username)}:${decode(proxy.password)}`).toString('base64')}` : null;
  const noProxy = noProxyList.split(',').map((e) => e.trim().toLowerCase()).filter(Boolean);

  /** `host[:port]`, `[v6]:port`: the name and the port (null: none). */
  function splitHostPort(s) {
    if (s.startsWith('[')) {
      const end = s.indexOf(']');
      const after = end < 0 ? '' : s.slice(end + 1);
      return [end < 0 ? s.slice(1) : s.slice(1, end), after.startsWith(':') ? Number(after.slice(1)) : null];
    }
    const parts = s.split(':');
    if (parts.length === 2 && /^\d+$/.test(parts[1])) return [parts[0], Number(parts[1])];
    return [s, null];
  }

  /** bitx's reading of a no-proxy entry (net.rs `no_proxy_matches`). */
  function matches(entry, host, port) {
    if (entry === '*') return true;
    const [name, entryPort] = splitHostPort(entry);
    if (entryPort !== null && entryPort !== port) return false;
    if (!/^[*.]/.test(name) && /[*.]$/.test(name)) {
      const prefix = name.replace(/\*+$/, '');
      return prefix !== '' && host.startsWith(prefix);
    }
    const labels = name.replace(/^\*+/, '').split('.').filter(Boolean).reverse();
    const hostLabels = host.split('.').filter(Boolean).reverse();
    return labels.length > 0 && labels.every((l, i) => hostLabels[i] === l);
  }

  function direct(host, port) {
    if (host === 'localhost' || host.endsWith('.localhost') || host === '::1' || /^127\./.test(host)) return true;
    if (host === proxyHost.toLowerCase()) return true;
    return noProxy.some((e) => matches(e, host, port));
  }

  function proxyError(message, code, cause) {
    const err = new Error(message);
    err.code = code;
    if (cause) err.cause = cause;
    return err;
  }

  /** A socket tunnelled through the proxy to `host:port` (CONNECT), or why there's none. */
  function tunnel(host, port, cb) {
    const target = host.includes(':') ? `[${host}]:${port}` : `${host}:${port}`;
    let done = false;
    let head = Buffer.alloc(0);
    const finish = (err, socket) => {
      if (done) return;
      done = true;
      sock.removeListener('data', onData);
      sock.removeListener('error', onError);
      sock.removeListener('end', onEnd);
      sock.setTimeout(0);
      // (no pause on success: TLS reads the socket's handle itself, which a paused socket stops)
      if (err) sock.destroy();
      cb(err, socket);
    };
    const onConnect = () => {
      let req = `CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n`;
      if (auth) req += `Proxy-Authorization: ${auth}\r\n`;
      sock.write(`${req}\r\n`);
    };
    const onData = (chunk) => {
      head = Buffer.concat([head, chunk]);
      const end = head.indexOf('\r\n\r\n');
      if (end < 0) {
        if (head.length > 64 * 1024) finish(proxyError(`the proxy ${shown} (${source}) sent no valid answer to CONNECT ${target}`, 'ERR_BITX_PROXY_TUNNEL'));
        return;
      }
      const status = head.subarray(0, end).toString('latin1').split('\r\n')[0];
      const m = /^HTTP\/1\.[01] (\d{3})\s*(.*)$/.exec(status);
      if (m && m[1] === '200') return finish(null, sock);
      const credentials = m && m[1] === '407' ? (auth ? ': it refused the credentials in the proxy URL' : ': it wants credentials (http://user:password@host:port, percent-encoded)') : '';
      finish(proxyError(`the proxy ${shown} (${source}) refused to tunnel to ${target}: ${status || 'no answer'}${credentials}`, 'ERR_BITX_PROXY_TUNNEL'));
    };
    const onError = (e) => finish(proxyError(`couldn't reach the proxy ${shown} (${source}) for ${target}: ${e.message}`, e.code || 'ERR_BITX_PROXY_TUNNEL', e));
    const onEnd = () => finish(proxyError(`the proxy ${shown} (${source}) closed the connection to CONNECT ${target}`, 'ERR_BITX_PROXY_TUNNEL'));
    const sock =
      proxy.protocol === 'https:'
        ? tls.connect({ host: proxyHost, port: proxyPort, servername: net.isIP(proxyHost) ? undefined : proxyHost }, onConnect)
        : net.connect({ host: proxyHost, port: proxyPort }, onConnect);
    sock.on('data', onData);
    sock.on('error', onError);
    sock.on('end', onEnd);
    sock.setTimeout(60000, () => finish(proxyError(`the proxy ${shown} (${source}) didn't answer CONNECT ${target} within 60s`, 'ETIMEDOUT')));
  }

  const kTunnel = Symbol('bitx proxy tunnel');
  /** An https agent whose connections are TLS over a tunnel through the proxy, with the TLS options of the agent it
   * stands in for (CAs, client certificate, strict-ssl). */
  class TunnelAgent extends https.Agent {
    constructor(options) {
      super(options);
      this[kTunnel] = true;
    }

    createConnection(options, cb) {
      const host = String(options.host || options.hostname || 'localhost').replace(/^\[|\]$/g, '');
      tunnel(host, Number(options.port) || 443, (err, socket) => {
        if (err) return cb(err);
        let secure;
        try {
          secure = super.createConnection({ ...options, socket });
        } catch (e) {
          socket.destroy();
          return cb(e);
        }
        cb(null, secure);
      });
    }
  }

  const AGENT_OPTIONS = ['ca', 'cert', 'key', 'pfx', 'passphrase', 'crl', 'rejectUnauthorized', 'ciphers', 'ecdhCurve', 'honorCipherOrder', 'minVersion', 'maxVersion', 'secureOptions', 'secureProtocol', 'sigalgs', 'checkServerIdentity', 'maxCachedSessions', 'maxSockets', 'maxFreeSockets', 'keepAlive', 'keepAliveMsecs'];
  const tunnels = new WeakMap();
  let defaultTunnel;
  function tunnelFor(agent) {
    const make = (from) => {
      const options = { keepAlive: true };
      for (const k of AGENT_OPTIONS) if (from && from[k] !== undefined) options[k] = from[k];
      return new TunnelAgent(options);
    };
    if (!agent || agent === https.globalAgent) return defaultTunnel || (defaultTunnel = make(https.globalAgent.options));
    let t = tunnels.get(agent);
    if (!t) tunnels.set(agent, (t = make(agent.options)));
    return t;
  }

  /** Whether a request on `agent` goes through the tunnel: the default agent, or a plain one (agentkeepalive's) - not
   * a proxy agent (agent-base's, Bit's own when its config names a proxy) or one that connects its own way. */
  function tunnelled(agent) {
    if (agent === undefined || agent === null || agent === false || agent === https.globalAgent) return true;
    if (!(agent instanceof http.Agent) || agent[kTunnel]) return false;
    if ('proxy' in agent || typeof agent.connect === 'function' || typeof agent.getProxyForUrl === 'function') return false;
    return !(agent.options && agent.options.socketPath);
  }

  /** The arguments of an `https.request` call, with the tunnel as its agent; null: it goes as it is. */
  function throughProxy(args) {
    let i = 0;
    let url = null;
    if (typeof args[0] === 'string') {
      url = new URL(args[0]);
      i = 1;
    } else if (args[0] instanceof URL) {
      url = args[0];
      i = 1;
    }
    const options = args[i] && typeof args[i] === 'object' ? args[i] : null;
    if (options && (options.socketPath || options.createConnection)) return null;
    const agent = options && 'agent' in options ? options.agent : undefined;
    if (!tunnelled(agent)) return null;
    const host = String((options && (options.hostname || options.host)) || (url && url.hostname) || 'localhost').replace(/^\[|\]$/g, '').toLowerCase();
    const port = Number((options && options.port) || (url && url.port)) || 443;
    if (direct(host, port)) return null;
    const out = args.slice();
    if (options) out[i] = { ...options, agent: tunnelFor(agent) };
    else out.splice(i, 0, { agent: tunnelFor(agent) });
    return out;
  }

  const request = https.request;
  function bitxProxyRequest(...args) {
    let routed = null;
    try {
      routed = throughProxy(args);
    } catch {}
    return request.apply(this, routed || args);
  }
  bitxProxyRequest.bitxProxy = true;
  https.request = bitxProxyRequest;
  https.get = function get(...args) {
    const req = https.request(...args);
    req.end();
    return req;
  };
  try {
    require('module').syncBuiltinESMExports();
  } catch {}
})();
