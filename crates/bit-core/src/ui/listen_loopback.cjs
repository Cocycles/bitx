// written by bitx: `bitx start`'s preview servers listen on this machine only. bitx start proxies them (connecting
// to 127.0.0.1), and `start --host` opens bitx's own port, never these. Loaded with `--require` through NODE_OPTIONS,
// so it applies in the preview process, its worker threads and the Node processes it starts.
//
// A listen on a port with no address, or on any spelling of "every interface" (`0.0.0.0`, `::`, `::0`,
// `0:0:0:0:0:0:0:0`, `::ffff:0.0.0.0`, `0`, ...: whatever parses to the unspecified address), is made a listen on
// 127.0.0.1. An explicit other address (a name, another IP) is kept.
'use strict';
const net = require('net');
if (!net.Server.prototype.listen.__bitxLoopback) {
  const listen = net.Server.prototype.listen;
  const unspecified = (h) => {
    if (h === undefined || h === null || h === '') return true;
    if (typeof h !== 'string') return false;
    const s = h.trim().replace(/^\[(.*)\]$/, '$1');
    try {
      // IPv6, normalized by the URL parser: every zero spelling is `[::]`, the mapped one `[::ffff:0:0]`
      if (s.includes(':')) return net.isIPv6(s) && ['[::]', '[::ffff:0:0]'].includes(new URL(`http://[${s}]`).hostname);
      // IPv4, in any form getaddrinfo accepts too (`0`, `0.0`, `0x0.0.0.0`, `00.0.0.0`)
      return /^[0-9a-fA-Fx.]+$/.test(s) && new URL(`http://${s}`).hostname === '0.0.0.0';
    } catch {
      return false;
    }
  };
  const isPort = (p) => typeof p === 'number' || (typeof p === 'string' && /^\d+$/.test(p));
  const patched = function (...args) {
    // listen() / listen(cb): any port
    if (args.length === 0 || typeof args[0] === 'function') args.unshift(0);
    if (isPort(args[0])) {
      // listen(port[, host][, backlog][, cb])
      if (typeof args[1] === 'string' || args[1] === undefined || args[1] === null) {
        if (unspecified(args[1])) args[1] = '127.0.0.1';
      } else {
        args.splice(1, 0, '127.0.0.1');
      }
    } else if (args[0] && typeof args[0] === 'object' && !(args[0] instanceof net.Server) && args[0].path === undefined && args[0].handle === undefined && args[0].fd === undefined && unspecified(args[0].host)) {
      args[0] = { ...args[0], host: '127.0.0.1' };
    }
    return listen.apply(this, args);
  };
  patched.__bitxLoopback = true;
  net.Server.prototype.listen = patched;
}
