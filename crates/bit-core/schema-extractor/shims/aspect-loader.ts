// @teambit/aspect-loader, what the extractor uses (scopes/harmony/aspect-loader/core-aspects.ts)
export const AspectLoaderAspect = { id: 'teambit.harmony/aspect-loader' };

export function getCoreAspectName(id: string): string {
  const [, ...name] = id.split('/');
  return name.join('.');
}

export function getCoreAspectPackageName(id: string): string {
  return `@teambit/${getCoreAspectName(id)}`;
}
