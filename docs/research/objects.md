# Bit scope object format — byte-level spec

Source: [teambit/bit](https://github.com/teambit/bit) @ 04867c1a8. Verified against 9,981 real objects in that repository's own scope (.git/bit) unless marked [unverified].

## Encoding (scopes/scope/objects/objects/object.ts)
Plaintext: `<Type> SP <40-hex hash> SP <size> NUL <body>` then zlib deflate (RFC1950, Node defaults, files start `78 9c`).
- Type = class name: Source, Component (=ModelComponent), Version, ScopeMeta, Symlink, Lane, ExportMetadata, VersionHistory, LaneHistory.
- size = `body.toString().length` = UTF-16 code units of lossy-UTF-8-decoded body (NOT bytes). Readers ignore it.
- Readers split at first NUL; header split on spaces -> [type, hash].
- Path: `<scope>/objects/<hash[0:2]>/<hash[2:]>`; atomic write via `.<base>.<pid>.<n>` + rename. Listing accepts 40-hex names only.
- Short hash 3..39 chars resolves by unique prefix.

## Hash per type (sha1 lowercase hex, strings as UTF-8; never over header/compressed bytes)
| Type | hash |
|---|---|
| Source | sha1(raw body bytes) |
| Component | sha1("scope/name") (or name if no scope) |
| VersionHistory | sha1("scope/name:VersionHistory") |
| LaneHistory | sha1("<laneHash>:LaneHistory") |
| ScopeMeta / Symlink | sha1(name) |
| ExportMetadata | sha1("ExportMetadata") |
| Version | RANDOM: sha1(uuidv4()) at tag/snap time (version-maker.ts:690) |
| Lane | RANDOM: sha1(uuidv4()) at lane creation |

Version/Lane hash isn't in the body — taken from the header on parse.
=> Version hashes are opaque; we may mint any 40-hex (e.g. deterministic from git data). Never rewrite existing ones.
`Version.calculateHash()` (content-based, version.ts:323-376) is only for local "modified" detection.

## Body JSON
Compact `JSON.stringify` (no whitespace), JS insertion key order. `pickBy(!!v)` where noted drops all falsy (keeps {} / []).

### Source
Raw bytes. Text files stored with LF EOL (`\r\n|\r` -> `\n`) unless binary (isbinaryfile). Also used for
flattenedEdges JSON, dependenciesGraph JSON, artifacts.

### Component (model-component.ts:887-919)
name, scope, versions{tag:hash}, lang, deprecated (kept if false), bindingPrefix, remotes[{url,name,date}],
schema?, detachedHeads? {heads?,deleted?,current?}, local? (truthy), state? {versions:{v:{local?}}},
orphanedVersions? (non-empty), head?
Validation: no duplicate hashes in versions; harmony comps with versions need head.

### Version (version.ts:619-662), pickBy
files[{file,relativePath,name,test}] (all keys always present), mainFile, bindingPrefix, schema,
log{message,date(epoch ms string),username?,email?}, docs, dependencies[], devDependencies[],
flattenedDependencies[] (omitted if Ref), flattenedDependenciesRef, flattenedEdges[] (omitted if Ref), flattenedEdgesRef,
dependenciesGraphRef, extensions[], packageDependencies{}, devPackageDependencies{}, peerPackageDependencies{}, overrides{},
buildStatus, packageJsonChangedProps{}, parents[hash], squashed{previousParents[],laneId{scope,name}},
unrelated{head,laneId}, bitVersion, modified[Log], origin{id{scope,name},lane?{scope,name,hash}}, hidden, batchId
- Dependency: `{"id":{"scope","name","version"},"relativePaths":[],packageName?,versionRange?}`; id.scope required.
- Extension: {extensionId: IdObj?, config, data, legacyId, name, newExtensionId} (undefined dropped).
  Builder artifacts: extensions[teambit.pipelines/builder].data.artifacts[].files -> [{relativePath,file,url?}].
- refs() order: files, parents, artifacts, flattenedEdgesRef, dependenciesGraphRef, flattenedDependenciesRef.

### Lane (lane.ts:100-123), pickBy
name, scope, components[{id{scope,name},head,isDeleted?}], log{date,username?,email?,profileImage?},
readmeComponent{id,head|null}, forkedFrom{scope,name}, schema ("1.0.0"), updateDependents["scope/name@hash"], overrideUpdateDependents

### VersionHistory
{name, scope, versions:[{hash,parents[],unrelated?,squashed?[]}], graphCompleteRefs:[]}

### LaneHistory
{name, scope, laneHash, history:{<uuid>:{log{date,username?,email?,message?}, components["id@hash"], deleted?[], updateDependents[]}}}

### ScopeMeta {license?, name}; Symlink {scope,name,realScope}; ExportMetadata {exportVersions[{id,versions[],head}]}

## Scope dir files
- index.json (2-space): {"components":[{"id":{"scope","name"},"isSymlink":bool,"hash"}],"lanes":[{"id","hash"}]}; rebuildable.
- scope.json (4-space): name, remotes{}, resolverPath, license, groupName, version, lanes{current,tracking[],new[]}, config.
- refs/remotes/<scope>/<lane> (2-space): [{"id":{"scope","name"},"head"}]; default lane `main`.
- unmerged.json, staged-snaps (hash per line), tmp/, cache/, last-export.json.

## Tags & snaps
Tag = Component.versions["1.2.3"] = versionHash (semver only); orphanedVersions for tags outside head history.
Snap = unnamed; appears as Component.head, lane components[].head, Version.parents, VersionHistory.
Adding on main: head = new, parents = [prev head].

## Wire: ObjectList tar (object-list.ts)
tar-stream entries `<scope>/<hash>` (or `<hash>`) containing the exact on-disk deflated bytes.
Fetch response: first `.BIT.START` {"schema":"1.0.0","scopeName"}, last `.BIT.END` {"numOfFiles","scopeName"}, `.BIT.ERROR` on error.
Push body: plain toTar() (no START/END).
- Fetch: POST {url}/api/scope/fetch JSON {ids, fetchOptions{fetchSchema:"0.0.3", type:component|lane|object, ...}} -> tar.
- Push: POST {url}/api/scope/put tar body, header `push-options` JSON -> JSON ids.
- Central: POST {url}/api/put tar, headers x-objects-hash (sha1 over compressed buffers), x-verb.
(see protocol.md for full remote spec)

## Gaps
cleanObject semantics; SchemaName constants; toModelObjectsHook mutations; cloud object transformers.
