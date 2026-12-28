// A component's styles: `import s from './x.module.css'` gives its class names, scoped to it by esbuild
// (local-css), so two components can both have `.row` without clashing.
declare module '*.module.css' {
  const classes: Record<string, string>;
  export default classes;
}
