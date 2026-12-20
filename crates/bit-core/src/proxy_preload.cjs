// written by bitx: HTTPS requests of Node's `https` module through the proxy bitx was given (HTTPS_PROXY and its
// kin, or `bitx config set https_proxy`/`proxy`), for Bit's engine - the Node process bitx loads Bit's framework in,
// whose scope requests (remote resolution, object fetches from bit.cloud) pass an agent of their own and never read
// the proxy environment variables. BITX_HTTPS_PROXY: the proxy (http:// or https://, credentials in its URL sent as
// Proxy-Authorization on CONNECT); BITX_NO_PROXY: hosts that go direct (comma-separated: `example.com` and
// `example.com.` match it and its subdomains, `*` every host, `host:port` that port only, `10.*`, `192.168.` and
// `intranet*` a prefix; no CIDR ranges); loopback (localhost, 127.x, ::1, 0.0.0.0, ::ffff:127.x) always goes direct.
// A request whose agent is a proxy agent already (Bit's own when its config names a proxy), one whose agent connects
// its own way (a class with its own createConnection), or that brings its own connection (`socketPath`,
// `createConnection`), is left as it is.
//
// Bit's engine only: bitx puts the settings on the commands that start it (node_env.rs `engine_process`), never in
// its own environment, and this process takes them out of its environment, so what it starts in turn - the user's
// app servers, dev servers, testers' workers - doesn't get them. BITX_NODE_PROXY=all keeps them, for every Node
// process under bitx. What the engine's process asks itself - an app type that serves in-process - goes through the
// proxy. (A worker thread the engine starts has its own `https` module, unpatched: Bit's scope requests run on the
// main thread.) CAs: the tunnelled TLS uses the request's own agent's (legacy Bit's network.ca / cafile) and Node's
// NODE_EXTRA_CA_CERTS; bitx's own network.ca isn't passed here.
'use strict';
(() => {
  const https = require('https');
  const env = process.env;
  const url = env.BITX_HTTPS_PROXY;
  const source = env.BITX_HTTPS_PROXY_SOURCE || 'HTTPS_PROXY';
  const noProxyList = env.BITX_NO_PROXY || '';
  if (url && String(env.BITX_NODE_PROXY || '').trim().toLowerCase() !== 'all') {
    delete env.BITX_HTTPS_PROXY;
    delete env.BITX_HTTPS_PROXY_SOURCE;
    delete env.BITX_NO_PROXY;
  }
  if (!url || https.request.bitxProxy) return;
  let proxy;
  try {
    proxy = new URL(url);
  } catch {
    // (never the URL itself: it may hold the proxy's password)
    process.stderr.write(`bitx: the proxy from ${source} isn't a valid URL (http://user:password@host:port, credentials percent-encoded): Bit's requests go direct\n`);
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

  /** bitx's reading of a no-proxy entry - kept identical to net.rs `no_proxy_matches` (loopback, below, is the
   * preload's own: bitx's clients send it direct only when NO_PROXY names it). `host`: lower-cased. */
  function matches(entry, host, port) {
    if (entry === '*') return true;
    host = host.replace(/\.$/, '');
    const [name, entryPort] = splitHostPort(entry);
    if (entryPort !== null && entryPort !== port) return false;
    // a prefix: up to a trailing `*` (`10.*`, `intranet*`), or an IP address's leading octets (`192.168.`)
    if (!/^[*.]/.test(name) && (name.endsWith('*') || (name.endsWith('.') && /^[\d.]+$/.test(name)))) {
      const prefix = name.replace(/\*+$/, '');
      return prefix !== '' && host.startsWith(prefix);
    }
    // a name and its subdomains (a fully qualified `example.com.` as `example.com`)
    const labels = name.replace(/^\*+/, '').replace(/\.$/, '').split('.').filter(Boolean).reverse();
    const hostLabels = host.split('.').filter(Boolean).reverse();
    return labels.length > 0 && labels.every((l, i) => hostLabels[i] === l);
  }

  function loopback(host) {
    if (host === 'localhost' || host.endsWith('.localhost') || host === '0.0.0.0' || /^127\./.test(host)) return true;
    if (!net.isIPv6(host)) return false;
    let canonical;
    try {
      canonical = new URL(`http://[${host}]/`).hostname;
    } catch {
      return false;
    }
    // ::1, ::, ::ffff:127.x (`::ffff:7f00:1`), ::ffff:0.0.0.0, however written
    return canonical === '[::1]' || canonical === '[::]' || canonical === '[::ffff:0:0]' || /^\[::ffff:7f[0-9a-f]{2}:/.test(canonical);
  }

  function direct(host, port) {
    if (loopback(host)) return true;
    if (host === proxyHost.toLowerCase()) return true;
    return noProxy.some((e) => matches(e, host, port));
  }

  function proxyError(message, code, cause) {
    const err = new Error(message);
    err.code = code;
    if (cause) err.cause = cause;
    return err;
  }

  /** A socket tunnelled through the proxy to `host:port` (CONNECT), or why there's none. `opts`: `timeout` (ms of
   * silence after which `onTimeout` is called, as a request's own timeout), `lookup`, `family` (to reach the proxy).
   * Returns a function that gives up on it (a request destroyed or aborted while the proxy hasn't answered). */
  function tunnel(host, port, opts, cb) {
    const target = host.includes(':') ? `[${host}]:${port}` : `${host}:${port}`;
    let done = false;
    let head = Buffer.alloc(0);
    // (a proxy that never answers: given up on, whatever the request's own timeout)
    const cap = setTimeout(() => finish(proxyError(`the proxy ${shown} (${source}) didn't answer CONNECT ${target} within 60s`, 'ETIMEDOUT')), 60000);
    cap.unref();
    const finish = (err, socket) => {
      if (done) return;
      done = true;
      clearTimeout(cap);
      sock.removeListener('data', onData);
      sock.removeListener('error', onError);
      sock.removeListener('end', onEnd);
      sock.removeListener('timeout', onSilence);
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
    const onSilence = () => opts.onTimeout && opts.onTimeout();
    const where = { host: proxyHost, port: proxyPort, lookup: opts.lookup, family: opts.family };
    const sock = proxy.protocol === 'https:' ? tls.connect({ ...where, servername: net.isIP(proxyHost) ? undefined : proxyHost }, onConnect) : net.connect(where, onConnect);
    sock.on('data', onData);
    sock.on('error', onError);
    sock.on('end', onEnd);
    if (opts.timeout > 0) {
      sock.setTimeout(opts.timeout);
      sock.on('timeout', onSilence);
    }
    return (err) => finish(err);
  }

  const kTunnel = Symbol('bitx proxy tunnel');
  const kRequest = Symbol('bitx proxy request');

  /** A request given up on before it had a socket: its own error (an AbortError), else Node's for a destroyed
   * request. */
  function hangUp(err) {
    if (err) return err;
    const e = new Error('socket hang up');
    e.code = 'ECONNRESET';
    return e;
  }

  /** An https agent whose connections are TLS over a tunnel through the proxy, with the TLS options of the agent it
   * stands in for (CAs, client certificate, strict-ssl, secure context, ALPN). While the proxy hasn't answered, the
   * request's `destroy()` (its AbortSignal too) gives up on the tunnel and its `timeout` is its 'timeout' event, as
   * on a socket. */
  class TunnelAgent extends https.Agent {
    constructor(options) {
      super(options);
      this[kTunnel] = true;
    }

    addRequest(req, options) {
      return super.addRequest(req, { ...options, [kRequest]: req });
    }

    createConnection(options, cb) {
      const req = options[kRequest];
      if (req && req.destroyed) return void cb(hangUp());
      const host = String(options.host || options.hostname || 'localhost').replace(/^\[|\]$/g, '');
      let giveUp = null;
      let destroy = null;
      if (req) {
        destroy = req.destroy;
        req.destroy = function (err) {
          if (giveUp) giveUp(hangUp(err));
          return destroy.call(this, err);
        };
      }
      const restore = () => {
        if (req && destroy) req.destroy = destroy;
      };
      giveUp = tunnel(host, Number(options.port) || 443, { timeout: options.timeout, lookup: options.lookup, family: options.family, onTimeout: () => req && req.emit('timeout') }, (err, socket) => {
        restore();
        if (err) return cb(err);
        let secure;
        try {
          const { [kRequest]: _, ...tlsOptions } = options;
          secure = super.createConnection({ ...tlsOptions, socket });
        } catch (e) {
          socket.destroy();
          return cb(e);
        }
        cb(null, secure);
      });
    }
  }

  const AGENT_OPTIONS = ['ca', 'cert', 'key', 'pfx', 'passphrase', 'crl', 'rejectUnauthorized', 'ciphers', 'ecdhCurve', 'honorCipherOrder', 'minVersion', 'maxVersion', 'secureOptions', 'secureProtocol', 'secureContext', 'sigalgs', 'checkServerIdentity', 'servername', 'ALPNProtocols', 'maxCachedSessions', 'maxSockets', 'maxFreeSockets', 'keepAlive', 'keepAliveMsecs', 'timeout', 'lookup', 'family'];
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

  /** Whether `agent` connects its own way: a class with its own createConnection (checks of its own, a socket of its
   * own) - but agentkeepalive's (Bit's scope agent), which only counts and times the sockets of https.Agent's. */
  function connectsItsOwnWay(agent) {
    const own = agent.createConnection;
    if (own === https.Agent.prototype.createConnection || own === http.Agent.prototype.createConnection) return false;
    const keepAlive = typeof agent.createSocketCount === 'number' && agent.options && agent.options.freeSocketTimeout !== undefined;
    return !keepAlive;
  }

  /** Whether a request on `agent` goes through the tunnel: the default agent, or a plain one (agentkeepalive's) - not
   * a proxy agent (agent-base's, Bit's own when its config names a proxy) or one that connects its own way. */
  function tunnelled(agent) {
    if (agent === undefined || agent === null || agent === false || agent === https.globalAgent) return true;
    if (!(agent instanceof http.Agent) || agent[kTunnel]) return false;
    if ('proxy' in agent || typeof agent.connect === 'function' || typeof agent.getProxyForUrl === 'function') return false;
    if (agent.options && agent.options.socketPath) return false;
    return !connectsItsOwnWay(agent);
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
