// bitx env get: what each of an env's services says about it (legacy GetEnvCmd.showEnv), asked from the installed
// Bit runtime - the services are Bit's own aspects (compiler, tester, linter, formatter, preview, pkg, dependencies,
// schema, generator, apps, scripts, …) and each renders itself from the env. bitx prints the result.
// argv: <bit package dir> <workspace root> <component id> [services, comma separated]
// stdout: {"env": "<env id>", "services": [{"id", "content"}]} (in the services slot's order)
// (runtime_harness.js and deps_cache_guard.js are prepended: path, Module, redirectEnvRoots, guardDependenciesCache,
// skipCompileCascade)

// the env's (and Bit's) own output must not reach the protocol stream
const protocol = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);

async function main() {
  const [bitDir, wsRoot, compId, servicesArg] = process.argv.slice(2);
  // (a sandbox running as root that may not chown: Bit's object writes keep working)
  tolerateChownRefusal();
  process.chdir(wsRoot);
  redirectEnvRoots(path.join(wsRoot, 'node_modules'));
  guardDependenciesCache(bitDir);
  fetchMissingSources(bitDir);
  shimBabelCreateTask();
  skipCompileCascade(bitDir);
  const { loadBit } = require(path.join(bitDir, 'dist', 'load-bit.js'));
  const harmony = await loadBit(wsRoot);
  const workspace = harmony.get('teambit.workspace/workspace');
  const envs = harmony.get('teambit.envs/envs');
  const wanted = servicesArg ? servicesArg.split(',') : undefined;
  const component = await workspace.get(await workspace.resolveComponentId(compId));
  if (!component) throw new Error(`component for env ${compId} was not found`);
  const env = envs.getEnv(component);
  const envRuntime = await envs.createEnvironment([component]);
  const context = envRuntime.getEnvExecutionContext();
  const list = await envs.getServices(env);
  const services = await Promise.all(
    list.services
      .filter(([id]) => !wanted || wanted.includes(id))
      .map(async ([id, service]) => ({ id, content: service.render ? String((await service.render(env, context)) ?? '') : '' }))
  );
  protocol(JSON.stringify({ env: env.id, services }));
}

main().then(
  () => process.exit(0),
  (err) => {
    process.stderr.write(`${(err && err.stack) || err}\n`);
    process.exit(1);
  }
);
