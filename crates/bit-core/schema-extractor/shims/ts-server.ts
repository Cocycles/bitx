// @teambit/ts-server's TsserverClient, the calls the extractor makes (quickinfo, typeDefinition, definition,
// signatureHelp), answered by tsserver's own session running in this process: the same responses as legacy's
// tsserver process - TypeScript's protocol conversions, not a reimplementation of them.
import * as path from 'path';

type Position = { line: number; character: number };

export class TsserverClient {
  private session: any;
  private seq = 0;
  private opened = new Set<string>();

  constructor(private ts: any, private projectPath: string) {
    const noop = () => {};
    const logger = {
      close: noop, hasLevel: () => false, loggingEnabled: () => false, perftrc: noop, info: noop, startGroup: noop,
      endGroup: noop, msg: noop, getLogFileName: () => undefined,
    };
    const host = {
      ...ts.sys,
      // the session's protocol output (responses, events) isn't stdout's: the extractor reads the returned values
      write: noop,
      writeMessage: noop,
      watchFile: () => ({ close: noop }),
      watchDirectory: () => ({ close: noop }),
      setTimeout, clearTimeout, setImmediate, clearImmediate,
      gc: undefined, trace: undefined, require: undefined,
    };
    this.session = new ts.server.Session({
      host,
      cancellationToken: ts.server.nullCancellationToken,
      useSingleInferredProject: false,
      useInferredProjectPerProjectRoot: false,
      typingsInstaller: ts.server.nullTypingsInstaller,
      byteLength: Buffer.byteLength,
      hrtime: process.hrtime,
      logger,
      canUseEvents: false,
    });
  }

  private request(command: string, args: any): any {
    this.seq += 1;
    const r = this.session.executeCommand({ seq: this.seq, type: 'request', command, arguments: args });
    const body = r && r.response;
    return { seq: 0, type: 'response', command, request_seq: this.seq, success: body !== undefined, body };
  }

  private convertFileToAbsoluteIfNeeded(file: string) {
    return path.isAbsolute(file) ? file : path.join(this.projectPath, file);
  }

  private openIfNeeded(file: string) {
    if (this.opened.has(file)) return;
    this.request('open', { file });
    this.opened.add(file);
  }

  // each answer on its own event-loop turn, in request order: what legacy's tsserver process gives (a response is
  // an I/O event) - the extractor's concurrent transformers (Promise.all over members) interleave by it, and the
  // order they first meet type references in is the order of the schema's internals
  private async at(command: string, file: string, position: Position) {
    const absFile = this.convertFileToAbsoluteIfNeeded(file);
    this.openIfNeeded(absFile);
    const r = this.request(command, { file: absFile, line: position.line, offset: position.character });
    await new Promise((resolve) => setImmediate(resolve));
    return r;
  }

  async getQuickInfo(file: string, position: Position) {
    return this.at('quickinfo', file, position);
  }

  async getTypeDefinition(file: string, position: Position) {
    return this.at('typeDefinition', file, position);
  }

  async getDefinition(file: string, position: Position) {
    return this.at('definition', file, position);
  }

  async getSignatureHelp(file: string, position: Position) {
    return this.at('signatureHelp', file, position);
  }

  killTsServer() {}
}
