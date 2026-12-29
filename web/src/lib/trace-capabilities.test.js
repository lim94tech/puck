import test from 'node:test';
import assert from 'node:assert/strict';
import {
  parseMcporterCalls,
  splitNativeMcpTitle,
  summarizeCapabilities,
  traceEventCapabilities,
} from './trace-capabilities.js';

const AVAILABLE = {
  mcpServers: ['playwright', 'drawio', 'Cooper', 'oe', 'ddp', 'observe-cn', 'mesh-admin', 'mesh-admin-pre', 'observe-us'],
  skills: ['cooper', 'ddp', 'ponytail'],
};

function tool(title, input, output = '') {
  return { kind: 'tool', title, input: typeof input === 'string' ? input : JSON.stringify(input), output, status: 'completed' };
}

test('native MCP tool names are split with mounted server names, including underscored servers', () => {
  assert.deepEqual(splitNativeMcpTitle('mcp__Cooper__readContent', AVAILABLE.mcpServers), { server: 'Cooper', tool: 'readContent' });
  assert.deepEqual(splitNativeMcpTitle('mcp__mesh-admin-pre__get_status', AVAILABLE.mcpServers), { server: 'mesh-admin-pre', tool: 'get_status' });
  assert.deepEqual(
    splitNativeMcpTitle('mcp__dc_openapi_mcp_server__channelList', ['dc_openapi_mcp_server']),
    { server: 'dc_openapi_mcp_server', tool: 'channelList' },
  );
  assert.equal(splitNativeMcpTitle('bash', AVAILABLE.mcpServers), null);
});

test('Skill tool call resolves id/name and output fallback', () => {
  const byId = traceEventCapabilities(tool('skill', { id: 'cooper' }, '<skill_content name="cooper">\n# Skill: cooper'), AVAILABLE);
  assert.deepEqual(byId.skills, [{ name: 'cooper', count: 1 }]);
  assert.deepEqual(byId.mcp, []);

  const byOutput = traceEventCapabilities(tool('skill', {}, '<skill_content name="ddp">'), AVAILABLE);
  assert.deepEqual(byOutput.skills, [{ name: 'ddp', count: 1 }]);

  const unnamed = traceEventCapabilities(tool('skill', {}, ''), AVAILABLE);
  assert.deepEqual(unnamed.skills, [{ name: '未命名 Skill', count: 1 }]);

  // Reading a SKILL.md through the ordinary read tool is not an explicit skill load.
  const read = traceEventCapabilities(tool('read', { file_path: '.agents/skills/cooper/SKILL.md' }), AVAILABLE);
  assert.deepEqual(read.skills, []);
});

test('native MCP calls are extracted from titles and canonicalized to mounted names', () => {
  const cap = traceEventCapabilities(tool('mcp__cooper__readContent', { resourceId: '1' }), AVAILABLE);
  assert.deepEqual(cap.mcp, [{ server: 'Cooper', tool: 'readContent', via: 'tool', count: 1 }]);
  assert.deepEqual(cap.skills, []);
});

test('mcporter shell calls are extracted in env-prefixed, --config and quoted forms', () => {
  const command = [
    'MCPORTER_NO_FORCE_EXIT=1 mcporter call oe.pipeline_createPipeline --args \'{"body":{}}\' --output json',
    'mcporter --config /root/puck/product/data/mcp/mcp.json call Cooper.readContent resourceId=1 --output json',
    'python3 - <<\'PY\'',
    'subprocess.run(["mcporter","call","ddp.getIssueDetail","issueId=707830"], check=False)',
    'PY',
    'mcporter call --help',
    'mcporter list Cooper',
  ].join('\n');
  const hits = parseMcporterCalls(command, AVAILABLE.mcpServers);
  assert.deepEqual(hits, [
    { server: 'oe', tool: 'pipeline_createPipeline', via: 'mcporter', count: 1 },
    { server: 'Cooper', tool: 'readContent', via: 'mcporter', count: 1 },
    { server: 'ddp', tool: 'getIssueDetail', via: 'mcporter', count: 1 },
  ]);
});

test('mcporter detection ignores unknown servers when a mounted list is available', () => {
  const hits = parseMcporterCalls('mcporter call not-mounted.run --output json', AVAILABLE.mcpServers);
  assert.deepEqual(hits, []);
});

test('dynamic mcporter targets do not swallow later dotted expressions like json.dumps', () => {
  const script = [
    "def call(tool, args):",
    "    cmd = ['mcporter', 'call', f'Cooper.{tool}', '--args', json.dumps(args), '--output', 'json']",
  ].join('\n');
  assert.deepEqual(parseMcporterCalls(script, []), []);
  // Without mounted metadata, a concrete call is still recognized.
  assert.deepEqual(parseMcporterCalls('mcporter call Cooper.readContent resourceId=1', []), [
    { server: 'Cooper', tool: 'readContent', via: 'mcporter', count: 1 },
  ]);
});

test('opencode execute-bridge calls are extracted and grouped', () => {
  const ev = tool('execute', {
    code: [
      'const r = await tools["Cooper"].readContent({resourceId: "1"});',
      'const m = await tools[\'Cooper\']?.getDocumentMetadata({resourceId: "1"});',
      'const d = await tools.ddp.getIssueDetail({issueId: 1});',
      'const helper = tools["Cooper"].readContent; // not a call',
    ].join('\n'),
  });
  const cap = traceEventCapabilities(ev, AVAILABLE);
  assert.deepEqual(cap.mcp, [
    { server: 'Cooper', tool: 'readContent', via: 'bridge', count: 1 },
    { server: 'Cooper', tool: 'getDocumentMetadata', via: 'bridge', count: 1 },
    { server: 'ddp', tool: 'getIssueDetail', via: 'bridge', count: 1 },
  ]);
});

test('execute-bridge ignores non-mounted servers when metadata is known', () => {
  const ev = tool('execute', { code: 'await tools["unmounted"].run({})' });
  assert.deepEqual(traceEventCapabilities(ev, AVAILABLE).mcp, []);
  // Without mounted metadata, the concrete call is still counted.
  assert.deepEqual(traceEventCapabilities(ev, {}).mcp, [
    { server: 'unmounted', tool: 'run', via: 'bridge', count: 1 },
  ]);
});

test('opencode-style shell trace yields MCP usage and keeps the shell tool visible', () => {
  const ev = tool(
    'mcporter --config /root/.mcporter/mcporter.json call Cooper.updateKnowledgeDocumentV2 --args \'{"resourceId":"1"}\'',
    { command: 'mcporter --config /root/.mcporter/mcporter.json call Cooper.updateKnowledgeDocumentV2 --args \'{"resourceId":"1"}\'' },
  );
  const cap = traceEventCapabilities(ev, AVAILABLE);
  assert.deepEqual(cap.mcp, [{ server: 'Cooper', tool: 'updateKnowledgeDocumentV2', via: 'mcporter', count: 1 }]);
});

test('same MCP tool called twice in one shell event is grouped with count 2', () => {
  const ev = tool('bash', {
    command: 'mcporter call ddp.getIssueDetail issueId=1; mcporter call ddp.getIssueDetail issueId=2',
  });
  const cap = traceEventCapabilities(ev, AVAILABLE);
  assert.deepEqual(cap.mcp, [{ server: 'ddp', tool: 'getIssueDetail', via: 'mcporter', count: 2 }]);
});

test('summary aggregates skills and MCP servers with first event indexes and totals', () => {
  const events = [
    { kind: 'thought', text: '先读 skill，再查文档' },
    tool('skill', { id: 'cooper' }, '<skill_content name="cooper">'),
    { kind: 'thought', text: '开始查' },
    tool('mcp__Cooper__readContent', { resourceId: '1' }),
    tool('bash', { command: 'mcporter call Cooper.getDocumentMetadata resourceId=1' }),
    tool('skill', { name: 'ddp' }, '<skill_content name="ddp">'),
    tool('bash', { command: 'mcporter call ddp.getIssueDetail issueId=707830' }),
    tool('bash', { command: 'ls -la' }),
    tool('mcp__Cooper__readContent', { resourceId: '2' }),
  ];
  const summary = summarizeCapabilities(events, AVAILABLE);
  assert.equal(summary.totalSkillCalls, 2);
  assert.equal(summary.totalMcpCalls, 4);
  assert.equal(summary.totalCalls, 6);
  assert.deepEqual(summary.usedSkillNames, ['cooper', 'ddp']);
  assert.deepEqual(summary.usedMcpNames, ['Cooper', 'ddp']);
  assert.deepEqual(summary.skills.map((s) => [s.name, s.count, s.firstIndex]), [['cooper', 1, 1], ['ddp', 1, 5]]);

  const cooper = summary.mcpServers.find((s) => s.name === 'Cooper');
  assert.equal(cooper.count, 3);
  assert.equal(cooper.firstIndex, 3);
  assert.deepEqual(cooper.eventIndexes, [3, 4, 8]);
  assert.deepEqual(cooper.tools.map((t) => [t.name, t.count]), [['readContent', 2], ['getDocumentMetadata', 1]]);
  assert.equal(summary.perEvent.get(0), undefined);
  assert.equal(summary.perEvent.get(1).skills[0].name, 'cooper');
  assert.equal(summary.perEvent.get(4).mcp[0].server, 'Cooper');
});

test('runs with no capability calls report empty usage and keep mounted lists separate', () => {
  const summary = summarizeCapabilities([tool('bash', { command: 'ls -la' })], AVAILABLE);
  assert.deepEqual(summary.skills, []);
  assert.deepEqual(summary.mcpServers, []);
  assert.equal(summary.totalCalls, 0);
  assert.equal(summary.mountedMcpNames.length, 9);
  assert.equal(summary.mountedSkillNames.length, 3);
});
