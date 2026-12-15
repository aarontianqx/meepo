// One-time import of configuration and memory from a running Meepo server into a fresh one.
//
//   node scripts/import-from-ts.mjs --from http://old:8080 --to http://new:8080 \
//     --from-admin-token <token> --to-admin-token <token> --users alice,bob \
//     [--secrets secrets.json] [--map-out map.json] [--dry-run]
//
// It reads the old server's REST API and writes the new one's. What moves: registries (providers
// and models, global instructions), each listed user's spaces they own (settings,
// model, members) and the memory entries of those spaces, and channels (when their secret is
// supplied). What does not: sessions, transcripts, tickets, schedules, enrollment and webhook
// tokens (stored only as hashes). Secrets the old API never returns come from `secrets.json`: a
// provider cannot be created without its key, so the script stops before writing anything when one
// is missing; a channel without its secret is skipped and reported.
//
// Private spaces are visible to their members only, even to a global admin, so the script acts as
// each user through the `x-meepo-user-id` header. Both servers must allow header identity
// (`MEEPO_ALLOW_INSECURE_HEADER_AUTH=1`) for the duration of the import, on a trusted network.
//
// `secrets.json`: { "providers": { "<providerId>": "<apiKey>" }, "channels": { "<channelId>": "<appSecret>" } }
import fs from 'node:fs';

const args = parseArgs(process.argv.slice(2));
const secrets = args.secrets ? JSON.parse(fs.readFileSync(args.secrets, 'utf8')) : {};
const dryRun = 'dry-run' in args;

const from = server(args.from, args['from-admin-token']);
const to = server(args.to, args['to-admin-token']);
const users = (args.users ?? '').split(',').filter(Boolean);
if (users.length === 0) fail('--users is required: the user ids whose spaces to import');

const report = {
  providers: 0,
  models: 0,
  spaces: 0,
  members: 0,
  memory: 0,
  channels: 0,
  skipped: [],
};
const spaceMap = {};

await importRegistries();
await importSpaces();
await importChannels();

console.log(JSON.stringify({ dryRun, ...report }, null, 2));
if (args['map-out']) fs.writeFileSync(args['map-out'], JSON.stringify(spaceMap, null, 2));

async function importRegistries() {
  const providers = await from.admin('GET', '/api/providers');
  // A provider cannot be created without its key, so check before anything is written.
  const keyless = providers.filter(({ id }) => !secrets.providers?.[id]).map(({ id }) => id);
  if (keyless.length > 0) fail(`secrets.providers needs an apiKey for: ${keyless.join(', ')}`);
  for (const { id, name, kind, baseUrl } of providers) {
    await to.admin('PUT', '/api/providers', {
      id,
      name,
      kind,
      baseUrl,
      apiKey: secrets.providers[id],
    });
    report.providers += 1;
  }
  for (const model of await from.admin('GET', '/api/models')) {
    const {
      id,
      providerId,
      contextWindow,
      maxTokens,
      reasoningEfforts,
      defaultEffort,
      imageInput,
      isDefault,
    } = model;
    await to.admin('PUT', '/api/models', {
      id,
      providerId,
      model: model.model,
      contextWindow,
      maxTokens,
      reasoningEfforts,
      ...(defaultEffort && { defaultEffort }),
      imageInput,
      isDefault,
    });
    report.models += 1;
  }
  const { instructions } = await from.admin('GET', '/api/settings/instructions');
  await to.admin('PUT', '/api/settings/instructions', { instructions });
}

async function importSpaces() {
  for (const user of users) {
    for (const old of await from.as(user, 'GET', '/api/spaces')) {
      if (spaceMap[old.id]) continue;
      const members = await from.as(user, 'GET', `/api/spaces/${enc(old.id)}/members`);
      const owner = members.find((member) => member.role === 'owner');
      if (owner?.userId !== user) continue; // imported with its own owner

      const created = await to.as(user, 'POST', '/api/spaces', {
        name: old.name,
        description: old.description,
        instructions: old.instructions,
        requiredTags: old.requiredTags,
        timezone: old.timezone,
        promptPreset: old.promptPreset,
      });
      created.id ??= `dry-run-${old.id}`; // a dry run creates nothing
      spaceMap[old.id] = created.id;
      report.spaces += 1;
      if (old.model)
        await to.as(user, 'PUT', `/api/spaces/${enc(created.id)}/model`, { model: old.model });
      for (const member of members.filter((m) => m.userId !== user)) {
        await to.as(user, 'POST', `/api/spaces/${enc(created.id)}/members`, {
          userId: member.userId,
        });
        report.members += 1;
      }
      await importMemory(user, old.id, created.id);
    }
  }
}

async function importMemory(user, oldSpaceId, newSpaceId) {
  const entries = await from.as(user, 'GET', `/api/memory?spaceId=${enc(oldSpaceId)}&limit=500`);
  if (entries.length >= 500)
    report.skipped.push(`space ${oldSpaceId}: memory list may be truncated at 500 entries`);
  for (const meta of entries) {
    const content = await readMemory(user, oldSpaceId, meta.path);
    await to.as(user, 'PUT', `/api/memory/${encodePath(meta.path)}?spaceId=${enc(newSpaceId)}`, {
      description: meta.description,
      content,
      keywords: meta.keywords,
      pinned: meta.pinned,
      expected_revision: 0,
    });
    report.memory += 1;
  }
}

/** Reads a whole entry, following the byte-window pagination until the body is complete. */
async function readMemory(user, spaceId, path) {
  const url = (offset) =>
    `/api/memory/${encodePath(path)}?spaceId=${enc(spaceId)}&offset=${offset}`;
  const first = await from.as(user, 'GET', url(0));
  let content = first.content;
  let offset = first.nextOffset;
  while (offset < first.totalBytes) {
    const next = await from.as(user, 'GET', url(offset));
    if (next.revision !== first.revision)
      fail(`memory ${path} changed while it was read; rerun the import`);
    if (next.nextOffset <= offset) fail(`memory ${path}: the read did not advance`);
    content += next.content;
    offset = next.nextOffset;
  }
  return content;
}

async function importChannels() {
  for (const channel of await from.admin('GET', '/api/channels')) {
    const spaceId = spaceMap[channel.spaceId];
    const appSecret = secrets.channels?.[channel.id];
    if (!spaceId) {
      report.skipped.push(`channel ${channel.id}: its space was not imported`);
      continue;
    }
    if (!appSecret) {
      report.skipped.push(`channel ${channel.id}: no appSecret supplied`);
      continue;
    }
    await to.admin('POST', '/api/channels', {
      type: channel.type,
      name: channel.name,
      appId: channel.appId,
      appSecret,
      spaceId,
      allowedOpenIds: channel.allowedOpenIds,
      boundChatIds: channel.boundChatIds,
    });
    report.channels += 1;
  }
}

/** A server's REST API as the admin, or as a header identity. Writes are skipped on a dry run. */
function server(base, adminToken) {
  if (!base) fail('--from and --to are required');
  const call = async (method, path, headers, body) => {
    if (dryRun && method !== 'GET') return {};
    const response = await fetch(base + path, {
      method,
      headers: { 'content-type': 'application/json', ...headers },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    if (!response.ok) fail(`${method} ${base}${path}: ${response.status} ${text}`);
    return text ? JSON.parse(text) : {};
  };
  return {
    admin: (method, path, body) =>
      call(method, path, { authorization: `Bearer ${adminToken}` }, body),
    as: (user, method, path, body) => call(method, path, { 'x-meepo-user-id': user }, body),
  };
}

function enc(value) {
  return encodeURIComponent(value);
}

function encodePath(path) {
  return path.split('/').map(enc).join('/');
}

function parseArgs(argv) {
  const parsed = {};
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i].replace(/^--/, '');
    const next = argv[i + 1];
    if (next === undefined || next.startsWith('--')) parsed[key] = true;
    else {
      parsed[key] = next;
      i += 1;
    }
  }
  return parsed;
}

function fail(message) {
  console.error(message);
  process.exit(1);
}
