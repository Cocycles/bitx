# Bit CLI <-> bit.cloud wire protocol

B = a checkout of [teambit/bit](https://github.com/teambit/bit) (paths below are relative to it). UNVERIFIED items marked.

## Endpoints / resolution (B/components/legacy/constants/constants.ts:155-250)
- cloud_domain default `bit.cloud`; symphony = config `symphony_url` || `https://api.v2.bit.cloud` (bit.cloud) || `https://api.<domain>`.
- SYMPHONY_GRAPHQL `${symphony}/graphql`; hub exporter `${symphony}/exporter`; importer `${symphony}/importer/api/fetch` (feature-flagged, off by default).
- Login `https://bit.cloud/bit-login`; registry `https://node-registry.bit.cloud`.
- Transports: http(s) only (ssh dead), file:// local.
- Scope -> URL: scope.json/global `remotes` first (self-hosted); else POST symphony graphql
  `query GET_SCOPE($id: String!) { getScope(id: $id) { isLegacy apis { url } } }` (Bearer if token) -> apis.url.
  Always resolve via getScope; don't compute. "access denied" -> ScopeNotFoundOrDenied.
- All target scopes hub -> central hub export; none -> direct; mixed -> error.

## Common headers (http.ts:915-935)
Authorization: Bearer <token> (if any); x-request-scope: <local scope name>; connection: keep-alive;
x-client-version: semver (MUST be valid and > 0.0.782); x-request-id: uuid v4; x-verb: read|write (MUST match route; write routes 403 otherwise).
GraphQL: POST {host}/graphql {query, variables} with Authorization + x-verb.
Errors: JSON {code,message} or {error:{code}}: 127 ComponentNotFound, 128/130 PermissionDenied, 129 RemoteScopeNotFound,
131 MergeConflictOnRemote, 132 custom, 133 OldClientVersion, 135 ActionNotFound, 136 ClientIdInUse, 137 ServerIsBusy, 138 LaneNotFound.

## Per-scope REST (base = getScope apis.url, routes under /api)
| op | request | response |
|---|---|---|
| fetch | POST /api/scope/fetch, JSON {ids, fetchOptions}, x-verb read, x-bit-request-id <6-digit> | tar w/ .BIT.START/.BIT.END framing |
| put | POST /api/scope/put, raw tar body, header push-options {"clientId","persist"?}, x-verb write | JSON string[] |
| action | POST /api/scope/action JSON {name, options}, write | JSON |
| delete | POST /api/scope/delete JSON {ids,force,lanes}, write | JSON |
| health | GET /api/_health | 2xx |
Actions: ExportValidate, ExportPersist, RemovePendingDir, PendingDirStatus, FetchMissingDeps, FetchMissingHistory, FetchVersionHistory, PostSign.
Direct export: clientId=`${Date.now()}-${16hex}` -> put per scope -> ExportValidate {clientId,isResumingExport:true} -> ExportPersist {clientId} (3 tries) -> on fail RemovePendingDir.
Fetch retries: 5, factor 10, 1s..60s.

## Central hub
- Export: POST https://api.v2.bit.cloud/exporter/api/put; headers push-options {"origin":"export"|"sign"|"update-dependencies"|"lane-merge"|"tag",...},
  x-verb write, x-objects-hash = sha1 over all object buffers in order (retry dedupe; reuse x-request-id across retries).
  Body: raw tar of all objects, entry names `<scope>/<hash>` (ModelComponents, Versions, Sources, artifacts; Lane + LaneHistory for lanes).
  Response: NDJSON lines {message,data,end}; take line with end truthy. data = {successIds, failedScopes, exportId, errors, metadata?{jobs}}.
  Check data.isError (HTTP may be 200). UUID-format tokens rejected (LegacyTokenException).
- Delete: POST .../exporter/api/delete, delete-options {"force","idsAreLanes"}, body {componentIds} | {laneIds:["scope/lane"]}; NDJSON.

## GraphQL (per-scope, http.ts)
describe `{ scope { name } }`; list `scope{components(namespaces){id{scope version name} deprecation{isDeprecate}}}`;
log `scope{getLogs(id){message username email date hash tag}}`; latestVersions `scope{_legacyLatestVersions(ids)}`;
graph `graph(ids,filter){nodes{id component{id{name version scope}}} edges{sourceId targetId dependencyLifecycleType}}`;
listLanes `lanes{list(ids){id{name scope} components: laneComponentIds{name scope version}}}`;
hasObjects `scope{hasObjects(hashes)}`; show `scope{_getLegacy(id)}`.
Search (symphony): `searchComponents(query:{queryString,limit:20,filters?})` — note CLI hits `/graphql/graphql` (quirk).
User: `me { id username image displayName }`, `getUserOrganizations { id name }`.

## Fetch options (fetch-options.ts)
{type: component|lane|object, withoutDependencies:true, includeArtifacts:false, allowExternal: Boolean(lane), laneId?: "scope/lane",
includeVersionHistory?, ignoreMissingHead?, collectParents?, returnNothingIfGivenVersionExists?, includeLaneHistory?, includeUpdateDependents?,
fetchSchema:"0.0.3"}. ids: component -> "owner.scope/name@ver" (no ver = head); lane -> "scope/name"; object -> hashes.
Lane comps go to lane scope with laneId; others to own scope without laneId.

## Pack format
Uncompressed POSIX tar; entries `<hash>` (direct put/fetch) or `<scope>/<hash>` (hub). Content = on-disk deflated object.
Fetch framing: `.BIT.START` {"schema":"1.0.0","scopeName"}, objects, `.BIT.END` {"numOfFiles","scopeName"}, `.BIT.ERROR` text on failure.

## Auth
Login: local server on port 8888 (+1 if busy); open
`https://bit.cloud/bit-login?port=&clientId=<uuid>&responseType=token&deviceName=<host>&os=<platform>`;
callback `http://localhost:<port>/?token=&username=&clientId=&redirectUri=`. Store user.token, user.name; update npmrc.
Global config: `<CACHE_ROOT>/config/config.json`, CACHE_ROOT = $BIT_GLOBALS_DIR || ~/Library/Caches/Bit (mac & linux) || %LOCALAPPDATA%\Bit.
Env override BIT_CONFIG_USER_TOKEN; --token flag wins.
UNVERIFIED: scope-proxy auth layer in front of scope pods.

## npm registry
node-registry.bit.cloud proxies npmjs; auth Bearer user.token. .npmrc: `@<org>:registry=https://node-registry.bit.cloud`, `//node-registry.bit.cloud/:_authToken=`.
Package name `@<owner>/<scopeName>.<name / -> .>`.
CLI does NOT publish to bit registry: registry serves /tarballs/<id>.tgz from the scope's pkg artifact (built at tag or by Ripple CI).
=> new CLI must produce the pkg tar artifact in the builder extension format, or rely on Ripple (which uses old-style envs).
