// Lightweight capability-usage extraction for run traces.
//
// A run's meta lists every MCP server and Skill that was mounted for the session.
// That is the environment, not proof of use. The trace events contain the real
// calls, so the process drawer can highlight what the agent actually invoked:
//   - Skill tool calls (`title: "skill"`, input `{id|name}`)
//   - native MCP tools (`title: "mcp__<server>__<tool>"`)
//   - MCP calls made through mcporter in shell commands
//     (`mcporter ... call server.tool ...`)
//   - MCP calls made through opencode's execute bridge (`tools["server"].tool()`)
//
// Keep this module dependency-free and DOM-free so it can be unit tested.

const SKILL_TOOL_NAMES = new Set(['skill', 'skill_load', 'load_skill', 'use_skill']);
// `call` must be followed immediately by the `server.tool` argument (allowing
// only whitespace/quotes/commas). This avoids matching dynamic targets such as
// `f'Cooper.{tool}'` followed later by `json.dumps` inside a Python script.
const MCPORTER_CALL_RE = /\bmcporter\b[^\n;|&]{0,220}?\bcall\b(?:\s+|["',])+["']?([A-Za-z0-9][A-Za-z0-9_-]*)\.([A-Za-z0-9][A-Za-z0-9_.-]*)/gi;
// opencode's `execute` tool bridges MCP through a JS `tools` object:
//   tools["Cooper"].readContent({...}) / tools.Cooper.readContent({...})
const TOOL_BRIDGE_BRACKET_RE = /\btools\s*\[\s*["']([^"']+)["']\s*\]\s*(?:\?\.\s*|\.\s*)([A-Za-z_$][\w$]*)\s*\(/g;
const TOOL_BRIDGE_DOT_RE = /\btools\s*\.\s*([A-Za-z_$][\w$]*)\s*(?:\?\.\s*|\.\s*)([A-Za-z_$][\w$]*)\s*\(/g;

function textOf(value) {
  return typeof value === 'string' ? value : '';
}

function uniqueStrings(list) {
  const seen = new Set();
  const out = [];
  for (const item of list) {
    const s = textOf(item).trim();
    if (!s) continue;
    const key = s.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(s);
  }
  return out;
}

/** Tool input arrives as a JSON string in run_events, but tolerate objects and legacy fields. */
export function parseEventInput(raw) {
  if (raw == null || raw === '') return {};
  if (typeof raw === 'object') return Array.isArray(raw) ? { value: raw } : raw;
  const s = String(raw).trim();
  if (!s) return {};
  try {
    const parsed = JSON.parse(s);
    return parsed && typeof parsed === 'object' ? parsed : {};
  } catch {
    return {};
  }
}

function canonicalServer(name, availableServers) {
  const target = textOf(name).trim().toLowerCase();
  return availableServers.find((x) => x.toLowerCase() === target) || textOf(name).trim();
}

function canonicalSkill(name, availableSkills) {
  const target = textOf(name).trim().toLowerCase();
  return availableSkills.find((x) => x.toLowerCase() === target) || textOf(name).trim();
}

function availableNames(available, key) {
  const raw = available?.[key];
  if (!Array.isArray(raw)) return [];
  return uniqueStrings(raw);
}

/** Split `mcp__<server>__<tool>` using the mounted server list when possible. */
export function splitNativeMcpTitle(title, availableServers = []) {
  const value = textOf(title).trim();
  if (!/^mcp__/i.test(value)) return null;
  const rest = value.slice(5);
  if (!rest) return null;
  const servers = uniqueStrings(availableServers).sort((a, b) => b.length - a.length);
  for (const server of servers) {
    const lowerRest = rest.toLowerCase();
    const lowerServer = server.toLowerCase();
    if (lowerRest === lowerServer) return { server, tool: '' };
    if (lowerRest.startsWith(`${lowerServer}__`)) return { server, tool: rest.slice(server.length + 2) };
    if (lowerRest.startsWith(`${lowerServer}.`)) return { server, tool: rest.slice(server.length + 1) };
  }
  const sep = rest.indexOf('__');
  if (sep > 0) return { server: rest.slice(0, sep), tool: rest.slice(sep + 2) };
  const dot = rest.indexOf('.');
  if (dot > 0) return { server: rest.slice(0, dot), tool: rest.slice(dot + 1) };
  return { server: rest, tool: '' };
}

/** Find MCP CLI invocations inside a shell command. Known mounted servers win over lookalikes. */
export function parseMcporterCalls(command, availableServers = []) {
  const text = textOf(command);
  if (!text || !/mcporter/i.test(text)) return [];
  const servers = uniqueStrings(availableServers);
  const known = new Set(servers.map((x) => x.toLowerCase()));
  const found = new Map();
  const re = new RegExp(MCPORTER_CALL_RE.source, 'gi');
  let m;
  while ((m = re.exec(text)) !== null) {
    const rawServer = m[1].trim();
    const rawTool = m[2].replace(/[.,;:]+$/, '').trim();
    if (!rawServer || !rawTool) continue;
    const lower = rawServer.toLowerCase();
    if (known.size && !known.has(lower)) continue;
    const server = canonicalServer(rawServer, servers);
    const key = `${server.toLowerCase()}::${rawTool.toLowerCase()}`;
    const prev = found.get(key);
    if (prev) prev.count += 1;
    else found.set(key, { server, tool: rawTool, via: 'mcporter', count: 1 });
  }
  return [...found.values()];
}

/** Find MCP tool calls made through opencode's execute bridge (`tools[...]`). */
export function parseToolBridgeCalls(code, availableServers = []) {
  const text = textOf(code);
  if (!text || !/\btools\b/.test(text)) return [];
  const servers = uniqueStrings(availableServers);
  const known = new Set(servers.map((x) => x.toLowerCase()));
  const found = new Map();
  const scan = (re) => {
    let m;
    re.lastIndex = 0;
    while ((m = re.exec(text)) !== null) {
      const rawServer = m[1].trim();
      const rawTool = m[2].trim();
      if (!rawServer || !rawTool) continue;
      if (known.size && !known.has(rawServer.toLowerCase())) continue;
      const server = canonicalServer(rawServer, servers);
      const key = `${server.toLowerCase()}::${rawTool.toLowerCase()}`;
      const prev = found.get(key);
      if (prev) prev.count += 1;
      else found.set(key, { server, tool: rawTool, via: 'bridge', count: 1 });
    }
  };
  scan(TOOL_BRIDGE_BRACKET_RE);
  scan(TOOL_BRIDGE_DOT_RE);
  return [...found.values()];
}

function skillNamesInEvent(ev, input, availableSkills) {
  if (!SKILL_TOOL_NAMES.has(textOf(ev?.title).trim().toLowerCase())) return [];
  const names = [];
  for (const key of ['id', 'name', 'skill', 'skill_name', 'skillId', 'skill_id']) {
    const value = input?.[key];
    if (typeof value === 'string' && value.trim()) names.push(value.trim());
  }
  const output = textOf(ev?.output);
  for (const m of output.matchAll(/<skill_content\b[^>]*\bname=["']([^"']+)["']/gi)) {
    if (m[1]?.trim()) names.push(m[1].trim());
  }
  for (const m of output.matchAll(/^#\s*Skill:\s*([^\n]+?)\s*$/gim)) {
    if (m[1]?.trim()) names.push(m[1].trim());
  }
  const unique = uniqueStrings(names);
  if (!unique.length) return [{ name: '未命名 Skill', count: 1 }];
  // One skill tool call normally loads one skill. Keep all names if a malformed
  // executor reports more than one, but never duplicate case variants.
  const seen = new Set();
  const out = [];
  for (const raw of unique) {
    const name = canonicalSkill(raw, availableSkills);
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ name, count: 1 });
  }
  return out;
}

/**
 * Classify one trace event.
 * Returns { skills: [{name, count}], mcp: [{server, tool, via, count}] }.
 */
export function traceEventCapabilities(ev, available = {}) {
  const empty = { skills: [], mcp: [] };
  if (!ev || ev.kind !== 'tool') return empty;
  const servers = availableNames(available, 'mcpServers');
  const skills = availableNames(available, 'skills');
  const title = textOf(ev.title || 'tool');
  const input = parseEventInput(ev.input);

  const skillHits = skillNamesInEvent(ev, input, skills);
  const mcpHits = [];

  const native = splitNativeMcpTitle(title, servers);
  if (native) {
    mcpHits.push({
      server: canonicalServer(native.server, servers),
      tool: native.tool,
      via: 'tool',
      count: 1,
    });
  }

  // Some executors (notably opencode) route MCP through a shell bridge instead
  // of exposing native MCP tools. Parse those commands too.
  const command = textOf(input.command || input.cmd || input.commandLine || '');
  const commandCandidates = command ? [command] : (textOf(input._raw) ? [textOf(input._raw)] : []);
  if (!commandCandidates.length && /mcporter/i.test(title)) commandCandidates.push(title);
  for (const cmd of commandCandidates) {
    for (const hit of parseMcporterCalls(cmd, servers)) mcpHits.push(hit);
  }
  const bridgeCode = textOf(input.code || input.script || input.javascript || '');
  for (const hit of parseToolBridgeCalls(bridgeCode, servers)) mcpHits.push(hit);

  // Merge same tool within the same event (e.g. a shell command calls one tool twice).
  const grouped = new Map();
  for (const hit of mcpHits) {
    // Native calls take precedence over a duplicate shell reflection of the same call.
    const key = `${hit.server.toLowerCase()}::${hit.tool.toLowerCase()}`;
    const prev = grouped.get(key);
    if (prev) {
      prev.count += hit.count;
      if (hit.via === 'tool') prev.via = 'tool';
      else if (hit.via === 'bridge' && prev.via !== 'tool') prev.via = 'bridge';
    } else {
      grouped.set(key, { ...hit });
    }
  }

  return { skills: skillHits, mcp: [...grouped.values()] };
}

/**
 * Aggregate capability usage across a run, retaining the first event index for
 * chips that jump/scroll to the call in the timeline.
 */
export function summarizeCapabilities(events, available = {}) {
  const servers = availableNames(available, 'mcpServers');
  const skills = availableNames(available, 'skills');
  const skillMap = new Map();
  const mcpMap = new Map();
  const perEvent = new Map();
  let totalSkillCalls = 0;
  let totalMcpCalls = 0;

  (Array.isArray(events) ? events : []).forEach((ev, index) => {
    const cap = traceEventCapabilities(ev, available);
    if (!cap.skills.length && !cap.mcp.length) return;
    perEvent.set(index, cap);
    for (const hit of cap.skills) {
      const key = hit.name.toLowerCase();
      totalSkillCalls += hit.count;
      const row = skillMap.get(key);
      if (row) {
        row.count += hit.count;
        if (!row.eventIndexes.includes(index)) row.eventIndexes.push(index);
      } else {
        skillMap.set(key, {
          name: hit.name,
          count: hit.count,
          firstIndex: index,
          eventIndexes: [index],
        });
      }
    }
    for (const hit of cap.mcp) {
      totalMcpCalls += hit.count;
      const key = hit.server.toLowerCase();
      let row = mcpMap.get(key);
      if (!row) {
        row = {
          name: hit.server,
          count: 0,
          firstIndex: index,
          eventIndexes: [],
          tools: new Map(),
        };
        mcpMap.set(key, row);
      }
      row.count += hit.count;
      if (!row.eventIndexes.includes(index)) row.eventIndexes.push(index);
      const toolKey = hit.tool.toLowerCase();
      const tool = row.tools.get(toolKey);
      if (tool) tool.count += hit.count;
      else row.tools.set(toolKey, { name: hit.tool, count: hit.count });
    }
  });

  const byCountThenName = (a, b) => (b.count - a.count) || a.name.localeCompare(b.name);
  const mcpServers = [...mcpMap.values()]
    .map((row) => ({
      ...row,
      tools: [...row.tools.values()].sort(byCountThenName),
    }))
    .sort(byCountThenName);
  const skillList = [...skillMap.values()].sort(byCountThenName);

  return {
    skills: skillList,
    mcpServers,
    perEvent,
    totalSkillCalls,
    totalMcpCalls,
    totalCalls: totalSkillCalls + totalMcpCalls,
    usedSkillNames: skillList.map((s) => s.name),
    usedMcpNames: mcpServers.map((s) => s.name),
    mountedMcpNames: servers,
    mountedSkillNames: skills,
  };
}
