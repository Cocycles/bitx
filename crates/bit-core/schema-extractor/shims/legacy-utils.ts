// @teambit/legacy.utils, the two functions the extractor uses (components/legacy/utils, scopes/toolbox/path)
import normalize from 'normalize-path';

export function isRelativeImport(str: string): boolean {
  return str.startsWith('./') || str.startsWith('../') || str.startsWith('/') || str === '.' || str === '..';
}

export function pathNormalizeToLinux(pathToNormalize = ''): string {
  return normalize(pathToNormalize);
}
