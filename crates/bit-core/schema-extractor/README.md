# bitx schema extractor

legacy's TypeScript schema extractor - `TypeScriptExtractor`, `SchemaExtractorContext`, its transformers, and React's
API transformer - vendored from [teambit/bit](https://github.com/teambit/bit) (Apache-2.0) at `04867c1a8`
(`scopes/typescript/typescript`, `scopes/react/react/react.api.transformer.ts`, `react.schema.ts`), bundled into
`../src/ui/schema_extractor.cjs` (embedded in bitx) so bitx records the schema legacy records, without loading Bit.

What the extractor takes from Bit's aspects is shimmed (`shims/`): tsserver is tsserver's own session running in the
same process (`ts.server.Session`: the same protocol responses as legacy's tsserver process), and the component, its
component dependencies and the core aspects come from bitx in the job (see `entry.ts`).

`vendor/` is unmodified upstream code: to update it, copy the files again from a newer teambit/bit and rebuild.

Rebuild after changing anything here (Node needed only for this):

    npm install
    node build.mjs
