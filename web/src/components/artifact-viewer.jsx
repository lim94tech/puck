// Shared visual renderer for artifacts (artifact library, task detail, standalone preview).
// Markdown / JSON / YAML / TOML / image / draw.io are rendered visually; JSON/YAML/TOML get a
// collapsible structured tree plus a raw-text mode.
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { parse as parseYaml } from 'yaml';
import { parse as parseToml } from 'smol-toml';
import { Icon } from './icons.jsx';
import { Markdown } from './ui.jsx';

const IMAGE_EXTS = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif'];
const TEXT_KINDS = ['markdown', 'text', 'code', 'json', 'yaml', 'toml', 'drawio'];

export function artifactExt(meta) {
  return String(meta?.name || meta?.path || '').toLowerCase().split('?')[0].split('.').pop() || '';
}

export function isImageArtifact(meta) {
  if (!meta) return false;
  if (meta.kind === 'image') return true;
  return IMAGE_EXTS.includes(artifactExt(meta));
}

export function isMarkdownArtifact(meta) {
  if (!meta) return false;
  if (meta.kind === 'markdown') return true;
  return ['md', 'markdown'].includes(artifactExt(meta));
}

export function artifactFormat(meta) {
  if (!meta) return 'text';
  if (isImageArtifact(meta)) return 'image';
  if (isMarkdownArtifact(meta)) return 'markdown';
  const ext = artifactExt(meta);
  if (['json', 'jsonc'].includes(ext) || meta.kind === 'json') return 'json';
  if (['yaml', 'yml'].includes(ext) || meta.kind === 'yaml') return 'yaml';
  if (ext === 'toml' || meta.kind === 'toml') return 'toml';
  if (['drawio', 'dio'].includes(ext) || meta.kind === 'drawio') return 'drawio';
  if (ext === 'pdf' || meta.kind === 'pdf') return 'pdf';
  if (ext === 'docx' || meta.kind === 'docx') return 'docx';
  if (['xlsx', 'xls'].includes(ext) || meta.kind === 'xlsx') return 'xlsx';
  if (ext === 'pptx' || meta.kind === 'pptx') return 'pptx';
  if (ext === 'csv' || meta.kind === 'csv') return 'csv';
  if (ext === 'tsv' || meta.kind === 'tsv') return 'tsv';
  if (['html', 'htm'].includes(ext) || meta.kind === 'html') return 'html';
  if (TEXT_KINDS.includes(meta.kind)) return 'text';
  return 'text';
}

/** Formats whose payload must be fetched as raw bytes (rather than the text preview endpoint). */
export function needsRawPreview(meta) {
  return ['pdf', 'docx', 'xlsx', 'pptx'].includes(artifactFormat(meta));
}

export function artifactFormatLabel(format) {
  return ({ image: '图片', markdown: 'Markdown', json: 'JSON', yaml: 'YAML', toml: 'TOML', drawio: 'draw.io 图表', pdf: 'PDF 文档', docx: 'Word 文档', xlsx: 'Excel 表格', csv: 'CSV 表格', tsv: 'TSV 表格', pptx: 'PPT 演示文稿', html: '网页', text: '文本' })[format] || '文本';
}

// ---------------------------------------------------------------------------
// Structured tree (JSON / YAML / TOML)
// ---------------------------------------------------------------------------
function parseStructured(format, text) {
  if (format === 'json') return JSON.parse(text);
  if (format === 'yaml') return parseYaml(text);
  if (format === 'toml') return parseToml(text);
  return text;
}

function isDateLike(v) {
  return v instanceof Date || Boolean(v && typeof v === 'object' && typeof v.toISOString === 'function');
}

function isPlainObject(v) {
  if (v === null || typeof v !== 'object' || Array.isArray(v) || isDateLike(v)) return false;
  const proto = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

function scalarMeta(v) {
  if (v === null || v === undefined) return { kind: 'null', text: 'null' };
  if (isDateLike(v)) return { kind: 'date', text: (() => { try { const t = v.toISOString(); return t || String(v); } catch { return String(v); } })() };
  if (typeof v === 'string') return { kind: 'string', text: JSON.stringify(v) };
  if (typeof v === 'number') return { kind: 'number', text: String(v) };
  if (typeof v === 'boolean') return { kind: 'boolean', text: String(v) };
  return { kind: 'string', text: JSON.stringify(v) ?? String(v) };
}

function TreeLeaf(props) {
  const sm = () => scalarMeta(props.value);
  return (
    <div class="av-leaf">
      <Show when={props.label != null}><span class="av-key">{props.label}</span><span class="av-colon">:</span></Show>
      <span class={`av-val is-${sm().kind}`}>{sm().text}</span>
    </div>
  );
}

function TreeNode(props) {
  const v = () => props.value;
  const collection = () => Array.isArray(v()) || isPlainObject(v());
  const isArray = () => Array.isArray(v());
  const entries = () => {
    if (isArray()) return v().map((x, i) => [String(i), x]);
    if (isPlainObject(v())) return Object.entries(v());
    return [];
  };
  return (
    <Show when={collection()} fallback={<TreeLeaf label={props.label} value={v()} />}>
      <details class="av-node" open={props.depth < 2}>
        <summary class="av-summary">
          <span class="av-caret" aria-hidden="true" />
          <Show when={props.label != null}><span class="av-key">{props.label}</span><span class="av-colon">:</span></Show>
          <span class="av-collection">{isArray() ? `[ ${entries().length} 项 ]` : `{ ${entries().length} 项 }`}</span>
        </summary>
        <div class="av-children">
          <For each={entries()}>{([k, x]) => <TreeNode label={k} value={x} depth={props.depth + 1} />}</For>
        </div>
      </details>
    </Show>
  );
}

function StructuredArtifact(props) {
  const [mode, setMode] = createSignal('visual');
  const [copied, setCopied] = createSignal(false);
  let treeEl;
  const parsed = createMemo(() => {
    try {
      if (props.format === 'yaml' && !String(props.content || '').trim()) return { ok: false, error: '空文件' };
      if (props.format === 'toml' && !String(props.content || '').trim()) return { ok: false, error: '空文件' };
      return { ok: true, value: parseStructured(props.format, props.content) };
    } catch (e) {
      return { ok: false, error: e?.message || '解析失败' };
    }
  });
  const rawText = () => {
    if (props.format !== 'json') return props.content || '';
    try { return JSON.stringify(JSON.parse(props.content), null, 2); } catch { return props.content || ''; }
  };
  const contentKey = createMemo(() => `${props.format}\u0000${props.content}`);
  createEffect(on(contentKey, () => { setMode('visual'); setCopied(false); }));
  const setAll = (open) => { treeEl?.querySelectorAll('details').forEach((d) => { d.open = open; }); };
  const copy = async () => {
    try { await navigator.clipboard?.writeText(props.content || ''); setCopied(true); setTimeout(() => setCopied(false), 1800); } catch { setCopied(false); }
  };
  return (
    <Show when={parsed().ok} fallback={
      <div class="av-structured">
        <div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {artifactFormatLabel(props.format)} 解析失败：{parsed().error}；以下为原始文本。</div>
        <pre class="av-raw">{props.content}</pre>
      </div>
    }>
      <div class={`av-structured is-${props.format}`}>
        <div class="av-toolbar">
          <span class="av-format"><Icon name="CodeXml" size={13} /> {artifactFormatLabel(props.format)} · 结构化</span>
          <div class="av-mode-tabs" role="tablist" aria-label="查看方式">
            <button type="button" class={mode() === 'visual' ? 'is-on' : ''} onClick={() => setMode('visual')}>折叠树</button>
            <button type="button" class={mode() === 'raw' ? 'is-on' : ''} onClick={() => setMode('raw')}>原文</button>
          </div>
          <Show when={mode() === 'visual'}>
            <button type="button" class="av-tool-btn" onClick={() => setAll(true)}>全部展开</button>
            <button type="button" class="av-tool-btn" onClick={() => setAll(false)}>全部收起</button>
          </Show>
          <button type="button" class="av-tool-btn av-copy" onClick={copy}><Icon name={copied() ? 'Check' : 'Copy'} size={12} /> {copied() ? '已复制' : '复制原文'}</button>
        </div>
        <Show when={mode() === 'visual'} fallback={<pre class="av-raw">{rawText()}</pre>}>
          <div class="av-tree" ref={(el) => { treeEl = el; }}>
            <TreeNode label={null} value={parsed().value} depth={0} />
          </div>
        </Show>
      </div>
    </Show>
  );
}

// ---------------------------------------------------------------------------
// draw.io lightweight renderer
// ---------------------------------------------------------------------------
const escXml = (s) => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
const safeColor = (v, fallback) => {
  const s = String(v || '').trim();
  if (!s) return fallback;
  if (/^#[0-9a-fA-F]{3,8}$/.test(s) || /^rgba?\(\s*[\d.\s,%]+\)$/.test(s) || /^[a-zA-Z]+$/.test(s)) return s;
  return fallback;
};
const safeNum = (v, fallback = 0) => {
  const n = Number(v);
  return Number.isFinite(n) ? n : fallback;
};

function parseDrawioStyle(raw) {
  const out = {};
  for (const part of String(raw || '').split(';')) {
    if (!part) continue;
    const i = part.indexOf('=');
    if (i < 0) out[part.trim()] = true;
    else out[part.slice(0, i).trim()] = part.slice(i + 1).trim();
  }
  return out;
}

function sanitizeDrawioLabel(raw) {
  if (!raw) return '';
  const doc = new DOMParser().parseFromString(`<div>${raw}</div>`, 'text/html');
  const allowed = new Set(['B', 'STRONG', 'I', 'EM', 'U', 'S', 'BR', 'DIV', 'SPAN', 'P', 'UL', 'OL', 'LI', 'CODE', 'SUB', 'SUP']);
  const clean = (node) => {
    for (const child of Array.from(node.childNodes)) {
      if (child.nodeType === 1) {
        if (!allowed.has(child.tagName)) {
          clean(child);
          const frag = document.createDocumentFragment();
          while (child.firstChild) frag.appendChild(child.firstChild);
          child.replaceWith(frag);
        } else {
          for (const attr of Array.from(child.attributes)) child.removeAttribute(attr.name);
          clean(child);
        }
      }
    }
  };
  const root = doc.body.firstChild;
  clean(root);
  return root.innerHTML;
}

function drawioGeom(cell) {
  const g = cell ? Array.from(cell.children).find((x) => x.tagName === 'mxGeometry') : null;
  if (!g) return null;
  return { x: safeNum(g.getAttribute('x')), y: safeNum(g.getAttribute('y')), w: safeNum(g.getAttribute('width')), h: safeNum(g.getAttribute('height')) };
}

function renderDrawioPage(model) {
  const cells = Array.from(model.querySelectorAll('mxCell'));
  const cellById = new Map();
  for (const c of cells) { const id = c.getAttribute('id'); if (id) cellById.set(id, c); }
  const geomById = new Map();
  const offsetOf = (cell) => {
    let x = 0, y = 0, p = cell?.getAttribute('parent'), guard = 0;
    while (p && p !== '0' && p !== '1' && guard++ < 20) {
      const pe = cellById.get(p);
      if (!pe) break;
      const g = geomById.get(p) || drawioGeom(pe);
      if (g) { geomById.set(p, g); x += g.x; y += g.y; }
      p = pe.getAttribute('parent');
    }
    return { x, y };
  };

  const geomMap = new Map();
  for (const c of cells) {
    if (c.getAttribute('vertex') !== '1') continue;
    const g = drawioGeom(c);
    if (!g) continue;
    const off = offsetOf(c);
    geomMap.set(c.getAttribute('id'), { x: g.x + off.x, y: g.y + off.y, w: g.w, h: g.h });
  }

  const shapes = [];
  const edges = [];
  for (const c of cells) {
    const style = parseDrawioStyle(c.getAttribute('style'));
    const id = c.getAttribute('id');
    if (c.getAttribute('vertex') === '1') {
      const g = geomMap.get(id);
      if (!g) continue;
      const label = sanitizeDrawioLabel(c.getAttribute('value') || '');
      const fill = style.fillColor;
      const stroke = style.strokeColor;
      const noFill = !fill || fill === 'none';
      const noStroke = !stroke || stroke === 'none';
      if (noFill && noStroke && !label) continue;
      shapes.push({ id, g, style, label, fill: noFill ? 'none' : safeColor(fill, '#ffffff'), stroke: noStroke ? 'none' : safeColor(stroke, '#64748b') });
    } else if (c.getAttribute('edge') === '1') {
      const source = c.getAttribute('source');
      const target = c.getAttribute('target');
      const waypoints = Array.from(c.querySelectorAll('mxGeometry > Array[as="points"] > mxPoint')).map((p) => ({ x: safeNum(p.getAttribute('x')), y: safeNum(p.getAttribute('y')) }));
      edges.push({ id, source, target, style, waypoints, label: sanitizeDrawioLabel(c.getAttribute('value') || '') });
    }
  }

  if (!shapes.length && !edges.length) return { svg: '', error: '未找到可渲染的图形（可能为压缩格式或空图）' };

  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  const extend = (x, y) => { minX = Math.min(minX, x); minY = Math.min(minY, y); maxX = Math.max(maxX, x); maxY = Math.max(maxY, y); };
  for (const s of shapes) { extend(s.g.x, s.g.y); extend(s.g.x + s.g.w, s.g.y + s.g.h); }
  if (!Number.isFinite(minX)) { for (const e of edges) { for (const p of e.waypoints) extend(p.x, p.y); } }
  if (!Number.isFinite(minX)) return { svg: '', error: '图形缺少有效坐标' };
  const pad = 26;
  const vbX = minX - pad, vbY = minY - pad, vbW = Math.max(120, maxX - minX + pad * 2), vbH = Math.max(80, maxY - minY + pad * 2);
  const arrow = 'av-dio-arrow';
  let body = '';

  for (const s of shapes) {
    const { x, y, w, h } = s.g;
    const st = s.style;
    const flag = (v) => v === '1' || v === 'true' || v === true;
    const rounded = flag(st.rounded);
    const shape = st.shape === 'ellipse' || flag(st.ellipse) ? 'ellipse' : (st.shape === 'rhombus' || flag(st.rhombus)) ? 'rhombus' : 'rect';
    const sw = Math.max(0.5, safeNum(st.strokeWidth, 1.5));
    const dash = flag(st.dashed) ? ' stroke-dasharray="6 4"' : '';
    if (shape === 'ellipse') {
      body += `<ellipse cx="${x + w / 2}" cy="${y + h / 2}" rx="${w / 2}" ry="${h / 2}" fill="${s.fill}" stroke="${s.stroke}" stroke-width="${sw}"${dash}/>`;
    } else if (shape === 'rhombus') {
      body += `<polygon points="${x + w / 2},${y} ${x + w},${y + h / 2} ${x + w / 2},${y + h} ${x},${y + h / 2}" fill="${s.fill}" stroke="${s.stroke}" stroke-width="${sw}"${dash}/>`;
    } else {
      const rx = rounded ? Math.min(12, w / 2, h / 2) : 0;
      body += `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${rx}" fill="${s.fill}" stroke="${s.stroke}" stroke-width="${sw}"${dash}/>`;
    }
    if (s.label) {
      const fs = Math.max(8, Math.min(40, safeNum(st.fontSize, 12)));
      const color = safeColor(st.fontColor, '#0f172a');
      const align = st.align === 'left' ? 'flex-start' : st.align === 'right' ? 'flex-end' : 'center';
      const valign = st.verticalAlign === 'top' ? 'flex-start' : st.verticalAlign === 'bottom' ? 'flex-end' : 'center';
      body += `<foreignObject x="${x}" y="${y}" width="${w}" height="${h}"><div xmlns="http://www.w3.org/1999/xhtml" style="box-sizing:border-box;width:100%;height:100%;display:flex;align-items:${valign};justify-content:${align};text-align:${st.align === 'left' ? 'left' : st.align === 'right' ? 'right' : 'center'};padding:6px;overflow:hidden;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif;font-size:${fs}px;line-height:1.35;color:${color};white-space:normal;overflow-wrap:anywhere;">${s.label}</div></foreignObject>`;
    }
  }

  for (const e of edges) {
    const sg = geomMap.get(e.source);
    const tg = geomMap.get(e.target);
    const st = e.style;
    const points = [];
    if (sg) points.push({ x: sg.x + sg.w / 2, y: sg.y + sg.h / 2 });
    points.push(...e.waypoints);
    if (tg) points.push({ x: tg.x + tg.w / 2, y: tg.y + tg.h / 2 });
    if (points.length < 2) continue;
    const stroke = st.strokeColor && st.strokeColor !== 'none' ? safeColor(st.strokeColor, '#64748b') : '#64748b';
    const sw = Math.max(0.5, safeNum(st.strokeWidth, 1.5));
    const dash = (st.dashed === '1' || st.dashed === 'true' || st.dashed === true) ? ' stroke-dasharray="6 4"' : '';
    const endArrow = st.endArrow !== 'none';
    const d = points.map((p, i) => `${i === 0 ? 'M' : 'L'} ${p.x} ${p.y}`).join(' ');
    body += `<path d="${d}" fill="none" stroke="${stroke}" stroke-width="${sw}"${dash}${endArrow ? ` marker-end="url(#${arrow})"` : ''}/>`;
    if (e.label) {
      const mid = points[Math.floor(points.length / 2)];
      const fs = Math.max(8, Math.min(30, safeNum(st.fontSize, 11)));
      body += `<text x="${mid.x}" y="${mid.y - 5}" text-anchor="middle" font-size="${fs}" fill="${safeColor(st.fontColor, '#334155')}" style="paint-order:stroke;stroke:#fff;stroke-width:4px;stroke-linejoin:round;">${escXml(String(e.label).replace(/<br\s*\/?>/gi, ' ').replace(/<[^>]+>/g, ''))}</text>`;
    }
  }

  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${vbX} ${vbY} ${vbW} ${vbH}" role="img" aria-label="draw.io 图形预览" style="width:100%;height:auto;display:block;background:#fff"><defs><marker id="${arrow}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="#64748b"/></marker></defs>${body}</svg>`;
  return { svg, error: '' };
}

function parseDrawioPages(content) {
  const text = String(content || '');
  if (!text.trim()) return { pages: [], error: '空文件' };
  let doc;
  try {
    doc = new DOMParser().parseFromString(text, 'application/xml');
    if (doc.querySelector('parsererror')) return { pages: [], error: 'XML 解析失败' };
  } catch (e) {
    return { pages: [], error: e?.message || 'XML 解析失败' };
  }
  let diagrams = Array.from(doc.querySelectorAll('mxfile > diagram'));
  if (!diagrams.length) diagrams = [doc.documentElement];
  const pages = diagrams.map((node, i) => {
    const name = node.getAttribute?.('name') || `第 ${i + 1} 页`;
    let model = node.tagName === 'mxGraphModel' ? node : node.querySelector('mxGraphModel');
    if (!model) {
      const raw = String(node.textContent || '').trim();
      if (raw && !raw.startsWith('<')) return { name, svg: '', error: '检测到压缩的 draw.io 数据；当前轻量预览仅支持明文 XML，请下载后用 draw.io 打开' };
      return { name, svg: '', error: '未找到 mxGraphModel' };
    }
    return { name, ...renderDrawioPage(model) };
  });
  return { pages, error: '' };
}

function DrawioArtifact(props) {
  const [page, setPage] = createSignal(0);
  const parsed = createMemo(() => parseDrawioPages(props.content));
  const current = () => parsed().pages[page()] || null;
  const content = createMemo(() => props.content);
  createEffect(on(content, () => setPage(0)));
  return (
    <Show when={parsed().pages.length > 0} fallback={
      <div class="av-drawio">
        <div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> draw.io 解析失败：{parsed().error || '无有效图页'}；以下为原始 XML。</div>
        <pre class="av-raw">{props.content}</pre>
      </div>
    }>
      <div class="av-drawio">
        <div class="av-toolbar">
          <span class="av-format"><Icon name="Workflow" size={13} /> draw.io 图形预览</span>
          <Show when={parsed().pages.length > 1}>
            <div class="av-mode-tabs av-dio-pages" role="tablist" aria-label="图形页">
              <For each={parsed().pages}>
                {(p, i) => <button type="button" class={page() === i() ? 'is-on' : ''} onClick={() => setPage(i())}>{p.name}</button>}
              </For>
            </div>
          </Show>
          <span class="av-dio-hint">轻量渲染：矩形 / 圆角 / 椭圆 / 文本 / 连线；复杂图形请下载后用 draw.io 打开</span>
        </div>
        <Show when={current()?.error} fallback={<div class="av-dio-canvas" innerHTML={current()?.svg || ''} />}>
          <div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {current().error}</div>
          <pre class="av-raw">{props.content}</pre>
        </Show>
      </div>
    </Show>
  );
}

// ---------------------------------------------------------------------------
// Office / PDF / HTML previews (lazy-loaded parsers, raw bytes via ?raw=1)
// ---------------------------------------------------------------------------
async function fetchArtifactBuffer(src) {
  if (!src) throw new Error('缺少文件读取地址');
  const res = await fetch(src, { credentials: 'same-origin' });
  if (!res.ok) throw new Error(`读取文件失败（${res.status}）`);
  return res.arrayBuffer();
}

function DocxArtifact(props) {
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal('');
  const [pages, setPages] = createSignal(0);
  let host;
  let baseWidth = 0;
  let lastFit = '';
  let fitFrame = 0;
  let resizeObserver = null;
  const source = createMemo(() => props.src);
  const applyFit = () => {
    if (!host || !baseWidth) return;
    const avail = Math.max(180, host.clientWidth - 28);
    const fit = Math.min(1, Math.max(0.35, avail / baseWidth)).toFixed(4);
    if (fit === lastFit) return;
    lastFit = fit;
    host.style.setProperty('--docx-fit', fit);
  };
  const scheduleFit = () => { if (!fitFrame) fitFrame = requestAnimationFrame(() => { fitFrame = 0; applyFit(); }); };
  createEffect(on(source, (src) => {
    let alive = true;
    setLoading(true); setError(''); setPages(0); baseWidth = 0; lastFit = '';
    try { resizeObserver?.disconnect(); } catch { /* ignore */ }
    if (fitFrame) { cancelAnimationFrame(fitFrame); fitFrame = 0; }
    if (!src) { setLoading(false); setError('缺少文件读取地址'); return; }
    (async () => {
      try {
        const buf = await fetchArtifactBuffer(src);
        if (!alive || !host) return;
        host.style.removeProperty('--docx-fit');
        host.innerHTML = '';
        const mod = await import('docx-preview');
        await mod.renderAsync(buf, host, undefined, {
          className: 'docx', inWrapper: true, breakPages: true,
          ignoreLastRenderedPageBreak: true, useBase64URL: true,
          renderHeaders: true, renderFooters: true, renderComments: false,
        });
        if (alive) {
          const sections = Array.from(host.querySelectorAll('.docx-wrapper > section.docx'));
          baseWidth = Math.max(0, ...sections.map((el) => el.getBoundingClientRect().width || 0));
          applyFit();
          if (typeof ResizeObserver !== 'undefined') {
            resizeObserver = new ResizeObserver(scheduleFit);
            resizeObserver.observe(host);
          }
          const count = sections.length;
          setPages(count);
          setLoading(false);
        }
      } catch (e) {
        if (alive) { setError(e?.message || 'Word 预览失败'); setLoading(false); }
      }
    })();
    onCleanup(() => { alive = false; try { resizeObserver?.disconnect(); } catch { /* ignore */ } if (fitFrame) { cancelAnimationFrame(fitFrame); fitFrame = 0; } });
  }));
  return (
    <div class="av-office av-docx">
      <div class="av-toolbar">
        <span class="av-format"><Icon name="FileText" size={13} /> Word 文档</span>
        <span class="av-dio-hint av-toolbar-end">{pages() > 0 ? `按原版分页渲染 · 共 ${pages()} 页` : '按原版分页渲染 · 保留表格、图片与页眉页脚'}</span>
      </div>
      <Show when={loading()}><div class="av-office-loading"><Icon name="LoaderCircle" size={14} class="spin" /> 正在渲染 Word 文档…</div></Show>
      <Show when={error()}><div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {error()}；可下载后用 Word / WPS 查看。</div></Show>
      <div class="av-docx-host" ref={(el) => { host = el; }} />
    </div>
  );
}

function cellText(v) {
  if (v === null || v === undefined) return '';
  if (typeof v === 'boolean') return v ? 'TRUE' : 'FALSE';
  if (typeof v === 'number') return Number.isFinite(v) ? String(v) : '';
  if (typeof v === 'object') { try { return JSON.stringify(v); } catch { return String(v); } }
  return String(v);
}

function SheetTable(props) {
  const rows = () => props.rows || [];
  const cols = () => Math.max(1, props.cols || Math.max(0, ...rows().map((r) => r.length)));
  return (
    <div class="av-sheet-wrap">
      <table class="av-sheet-table">
        <tbody>
          <For each={rows()}>
            {(row, ri) => (
              <tr>
                <For each={Array.from({ length: cols() })}>
                  {(_, ci) => (
                    <Show when={ri() === 0} fallback={<td>{cellText(row[ci()])}</td>}>
                      <th>{cellText(row[ci()])}</th>
                    </Show>
                  )}
                </For>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

const SHEET_MAX_ROWS = 300;
const SHEET_MAX_COLS = 40;

function XlsxArtifact(props) {
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal('');
  const [sheets, setSheets] = createSignal([]);
  const [active, setActive] = createSignal(0);
  const source = createMemo(() => props.src);
  createEffect(on(source, (src) => {
    let alive = true;
    setLoading(true); setError(''); setSheets([]); setActive(0);
    if (!src) { setLoading(false); setError('缺少文件读取地址'); return; }
    (async () => {
      try {
        const buf = await fetchArtifactBuffer(src);
        const XLSX = await import('xlsx');
        const wb = XLSX.read(buf, { type: 'array', cellDates: true });
        const parsed = wb.SheetNames.map((name) => {
          const ws = wb.Sheets[name];
          let rows = XLSX.utils.sheet_to_json(ws, { header: 1, defval: '', raw: false });
          let maxCols = 0;
          for (const r of rows) maxCols = Math.max(maxCols, r.length);
          const totalRows = rows.length, totalCols = maxCols;
          rows = rows.slice(0, SHEET_MAX_ROWS).map((r) => r.slice(0, SHEET_MAX_COLS));
          return { name, rows, cols: Math.min(Math.max(1, totalCols), SHEET_MAX_COLS), totalRows, totalCols, truncated: totalRows > SHEET_MAX_ROWS || totalCols > SHEET_MAX_COLS };
        });
        if (alive) { setSheets(parsed); setLoading(false); }
      } catch (e) {
        if (alive) { setError(e?.message || 'Excel 解析失败'); setLoading(false); }
      }
    })();
    onCleanup(() => { alive = false; });
  }));
  const current = () => sheets()[active()] || null;
  return (
    <div class="av-office av-xlsx">
      <div class="av-toolbar">
        <span class="av-format"><Icon name="Table2" size={13} /> Excel 表格</span>
        <Show when={sheets().length > 1}>
          <div class="av-sheet-tabs" role="tablist" aria-label="工作表">
            <For each={sheets()}>
              {(s, i) => <button type="button" class={active() === i() ? 'is-on' : ''} role="tab" aria-selected={active() === i()} onClick={() => setActive(i())}>{s.name}</button>}
            </For>
          </div>
        </Show>
        <Show when={current()}>
          {(s) => <span class="av-sheet-meta av-toolbar-end">工作表 <b>{s().name}</b> · {s().rows.length} 行 × {s().cols} 列{s().truncated ? `（共 ${s().totalRows} 行 × ${s().totalCols} 列，仅预览前 ${SHEET_MAX_ROWS} 行 / ${SHEET_MAX_COLS} 列）` : ''}</span>}
        </Show>
      </div>
      <Show when={loading()}><div class="av-office-loading"><Icon name="LoaderCircle" size={14} class="spin" /> 正在渲染工作表…</div></Show>
      <Show when={error()}><div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {error()}；可下载后用 Excel / WPS 查看。</div></Show>
      <Show when={sheets().length > 0}>
        <Show when={current()}>
          {(s) => (
            <>
              <Show when={s().rows.length > 0} fallback={<div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> 这个工作表没有数据</div>}>
                <SheetTable rows={s().rows} cols={s().cols} />
              </Show>
            </>
          )}
        </Show>
      </Show>
    </div>
  );
}

function parseDelimited(text, delimiter = ',') {
  const s = String(text || '').replace(/^\uFEFF/, '');
  const rows = [];
  let row = [], cell = '', quoted = false;
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (quoted) {
      if (ch === '"') { if (s[i + 1] === '"') { cell += '"'; i++; } else quoted = false; }
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === delimiter) { row.push(cell); cell = ''; }
    else if (ch === '\n') { row.push(cell); rows.push(row); row = []; cell = ''; }
    else if (ch === '\r') { if (s[i + 1] !== '\n') { row.push(cell); rows.push(row); row = []; cell = ''; } }
    else cell += ch;
  }
  if (cell.length || row.length) { row.push(cell); rows.push(row); }
  return rows;
}

function CsvArtifact(props) {
  const isTsv = () => props.format === 'tsv';
  const parsed = createMemo(() => {
    const all = parseDelimited(props.content, isTsv() ? '\t' : ',');
    const totalRows = all.length;
    let totalCols = 0;
    for (const r of all) totalCols = Math.max(totalCols, r.length);
    const rows = all.slice(0, 500).map((r) => r.slice(0, 50));
    return { rows, cols: Math.min(Math.max(1, totalCols), 50), totalRows, totalCols, truncated: totalRows > 500 || totalCols > 50 };
  });
  return (
    <div class={`av-office ${isTsv() ? 'av-tsv' : 'av-csv'}`}>
      <div class="av-toolbar">
        <span class="av-format"><Icon name="Table2" size={13} /> {isTsv() ? 'TSV 表格' : 'CSV 表格'}</span>
        <span class="av-sheet-meta av-toolbar-end">{parsed().rows.length} 行 × {parsed().cols} 列{parsed().truncated ? `（共 ${parsed().totalRows} 行 × ${parsed().totalCols} 列，仅预览前 500 行 / 50 列）` : ''}</span>
      </div>
      <Show when={parsed().rows.length} fallback={<div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> 空 {isTsv() ? 'TSV' : 'CSV'} 文件</div>}>
        <SheetTable rows={parsed().rows} cols={parsed().cols} />
      </Show>
    </div>
  );
}

function PptxArtifact(props) {
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal('');
  const [pages, setPages] = createSignal(0);
  let host;
  const source = createMemo(() => props.src);
  createEffect(on(source, (src) => {
    let alive = true;
    let previewer = null;
    setLoading(true); setError(''); setPages(0);
    if (!src) { setLoading(false); setError('缺少文件读取地址'); return; }
    (async () => {
      try {
        const buf = await fetchArtifactBuffer(src);
        if (!alive || !host) return;
        host.innerHTML = '';
        const mod = await import('pptx-preview');
        // Wait one frame so the container has its final width (preview drawer / reader).
        await new Promise((resolve) => requestAnimationFrame(resolve));
        if (!alive || !host) return;
        const width = Math.max(280, Math.min(1120, (host.clientWidth || 900) - 30));
        previewer = mod.init(host, { width, mode: 'list' });
        await previewer.preview(buf);
        if (alive) {
          const count = previewer.slideCount || host.querySelectorAll('.pptx-preview-slide-wrapper').length;
          setPages(count);
          setLoading(false);
        }
      } catch (e) {
        if (alive) { setError(e?.message || 'PPT 预览失败'); setLoading(false); }
      }
    })();
    onCleanup(() => {
      alive = false;
      try { previewer?.destroy?.(); } catch { /* ignore */ }
    });
  }));
  return (
    <div class="av-office av-pptx">
      <div class="av-toolbar">
        <span class="av-format"><Icon name="Presentation" size={13} /> PPT 演示文稿</span>
        <span class="av-dio-hint av-toolbar-end">{pages() > 0 ? `按页纵向排列 · 共 ${pages()} 页` : '按页纵向排列 · 保留母版、图表与图片'}</span>
      </div>
      <Show when={loading()}><div class="av-office-loading"><Icon name="LoaderCircle" size={14} class="spin" /> 正在渲染 PPT 幻灯片…</div></Show>
      <Show when={error()}><div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {error()}；可下载后用 PowerPoint / WPS 查看。</div></Show>
      <div class="av-pptx-host" ref={(el) => { host = el; }} />
    </div>
  );
}

function PdfArtifact(props) {
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal('');
  const [pages, setPages] = createSignal(0);
  const [page, setPage] = createSignal(1);
  const [zoom, setZoom] = createSignal(1);
  const [stageWidth, setStageWidth] = createSignal(0);
  const [doc, setDoc] = createSignal(null);
  let stage, canvas;
  const source = createMemo(() => props.src);

  // Load the PDF once per source.
  createEffect(on(source, (src) => {
    let alive = true;
    let loaded = null;
    setLoading(true); setError(''); setPages(0); setPage(1); setZoom(1); setDoc(null);
    if (!src) { setLoading(false); setError('缺少文件读取地址'); return; }
    (async () => {
      try {
        const buf = await fetchArtifactBuffer(src);
        const pdfjs = await import('pdfjs-dist/build/pdf.mjs');
        const workerSrc = (await import('pdfjs-dist/build/pdf.worker.min.mjs?url')).default;
        pdfjs.GlobalWorkerOptions.workerSrc = workerSrc;
        const task = pdfjs.getDocument({ data: new Uint8Array(buf), useSystemFonts: true });
        loaded = await task.promise;
        if (!alive) { try { loaded.destroy(); } catch { /* ignore */ } return; }
        setPages(loaded.numPages);
        setDoc(loaded);
        setLoading(false);
      } catch (e) {
        if (alive) { setError(e?.message || 'PDF 解析失败'); setLoading(false); }
      }
    })();
    onCleanup(() => {
      alive = false;
      try { loaded?.destroy?.(); } catch { /* ignore */ }
    });
  }));

  // Track the stage width so the page fits the available space.
  createEffect(() => {
    if (!stage) return;
    let frame = 0;
    let lastW = 0;
    const apply = () => {
      const w = Math.round(stage.clientWidth || stage.getBoundingClientRect().width);
      if (w > 0 && w !== lastW) { lastW = w; setStageWidth(w); }
    };
    const schedule = () => { if (!frame) frame = requestAnimationFrame(() => { frame = 0; apply(); }); };
    apply();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(schedule);
    ro.observe(stage);
    onCleanup(() => { ro.disconnect(); if (frame) cancelAnimationFrame(frame); });
  });

  // Render the current page into a canvas (white page card on Puck's canvas).
  createEffect(() => {
    const pdf = doc();
    const n = page();
    const z = zoom();
    const w = stageWidth();
    if (!pdf || !canvas || w <= 0) return;
    let cancelled = false;
    let renderTask = null;
    (async () => {
      try {
        const pdfPage = await pdf.getPage(Math.min(Math.max(1, n), pdf.numPages));
        if (cancelled) return;
        const base = pdfPage.getViewport({ scale: 1 });
        const fit = Math.max(0.2, (w - 26) / base.width);
        const viewport = pdfPage.getViewport({ scale: fit * z });
        const dpr = Math.min(2, window.devicePixelRatio || 1);
        canvas.width = Math.max(1, Math.round(viewport.width * dpr));
        canvas.height = Math.max(1, Math.round(viewport.height * dpr));
        canvas.style.width = `${Math.round(viewport.width)}px`;
        canvas.style.height = `${Math.round(viewport.height)}px`;
        const ctx = canvas.getContext('2d');
        if (!ctx) throw new Error('浏览器不支持 Canvas');
        renderTask = pdfPage.render({ canvasContext: ctx, viewport, transform: dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : null });
        await renderTask.promise;
        if (!cancelled) setError('');
      } catch (e) {
        if (!cancelled && e?.name !== 'RenderingCancelledException') setError(e?.message || 'PDF 页面渲染失败');
      }
    })();
    onCleanup(() => { cancelled = true; try { renderTask?.cancel(); } catch { /* ignore */ } });
  });

  const go = (delta) => {
    setPage((p) => Math.min(Math.max(1, p + delta), Math.max(1, pages())));
    if (stage) stage.scrollTop = 0;
  };
  const zoomBy = (delta) => setZoom((v) => Math.min(2, Math.max(0.6, Math.round((v + delta) * 100) / 100)));
  return (
    <div class="av-office av-pdf" onKeyDown={(e) => { if (e.key === 'ArrowLeft') go(-1); else if (e.key === 'ArrowRight') go(1); }}>
      <div class="av-toolbar av-pdf-toolbar">
        <span class="av-format"><Icon name="FileText" size={13} /> PDF 文档</span>
        <div class="av-pager" role="group" aria-label="翻页">
          <button type="button" class="av-icon-btn" aria-label="上一页" title="上一页" disabled={loading() || page() <= 1} onClick={() => go(-1)}><Icon name="ChevronLeft" size={15} /></button>
          <span class="av-page-indicator"><b>{pages() > 0 ? page() : '–'}</b> / {pages() || '–'}</span>
          <button type="button" class="av-icon-btn" aria-label="下一页" title="下一页" disabled={loading() || page() >= pages()} onClick={() => go(1)}><Icon name="ChevronRight" size={15} /></button>
        </div>
        <div class="av-zoom" role="group" aria-label="缩放">
          <button type="button" class="av-icon-btn" aria-label="缩小" title="缩小" disabled={loading() || zoom() <= 0.6} onClick={() => zoomBy(-0.15)}><Icon name="ZoomOut" size={14} /></button>
          <button type="button" class="av-zoom-val" title="恢复适应宽度" onClick={() => setZoom(1)}>{Math.round(zoom() * 100)}%</button>
          <button type="button" class="av-icon-btn" aria-label="放大" title="放大" disabled={loading() || zoom() >= 2} onClick={() => zoomBy(0.15)}><Icon name="ZoomIn" size={14} /></button>
        </div>
        <span class="av-dio-hint av-toolbar-end">画布阅读 · 支持翻页与缩放</span>
      </div>
      <Show when={error()}><div class="av-parse-warn"><Icon name="TriangleAlert" size={13} /> {error()}；可下载后用 PDF 阅读器查看。</div></Show>
      <div class="av-pdf-stage" ref={(el) => { stage = el; }} tabindex="0" aria-label="PDF 页面">
        <canvas class="av-pdf-canvas" ref={(el) => { canvas = el; }} classList={{ 'is-empty': !doc() }} role="img" aria-label={`PDF 第 ${page()} 页，共 ${pages()} 页`} />
        <Show when={loading()}>
          <div class="av-pdf-loading"><Icon name="LoaderCircle" size={18} class="spin" /><span>正在读取 PDF…</span></div>
        </Show>
        <Show when={!loading() && !error() && pages() === 0}>
          <div class="av-pdf-loading"><span>PDF 没有可显示的页面</span></div>
        </Show>
      </div>
    </div>
  );
}

function HtmlArtifact(props) {
  const [mode, setMode] = createSignal('preview');
  const content = createMemo(() => props.content);
  createEffect(on(content, () => setMode('preview')));
  return (
    <div class="av-html">
      <div class="av-toolbar">
        <span class="av-format"><Icon name="Globe" size={13} /> HTML 网页</span>
        <div class="av-mode-tabs" role="tablist" aria-label="网页查看方式">
          <button type="button" class={mode() === 'preview' ? 'is-on' : ''} onClick={() => setMode('preview')}>网页预览</button>
          <button type="button" class={mode() === 'source' ? 'is-on' : ''} onClick={() => setMode('source')}>源码</button>
        </div>
        <span class="av-dio-hint">沙箱隔离渲染；引用外部 CSS / 图片 / 脚本需可联网</span>
      </div>
      <Show when={mode() === 'preview'} fallback={<pre class="av-raw">{props.content}</pre>}>
        <iframe class="av-html-frame" title={`${props.name || 'HTML'} 网页预览`} sandbox="allow-scripts allow-forms allow-popups" srcdoc={props.content || ''} />
      </Show>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Public viewer
// ---------------------------------------------------------------------------
export function ArtifactViewer(props) {
  const format = () => artifactFormat(props.artifact);
  const content = () => (typeof props.content === 'string' ? props.content : '');
  return (
    <div class={`av-root av-${format()}`}>
      <Show when={format() === 'image'}>
        <div class="av-image"><img src={props.imageSrc} alt={props.artifact?.name || '产物图片'} /></div>
      </Show>
      <Show when={format() === 'markdown'}>
        <Markdown class="av-md">{content()}</Markdown>
      </Show>
      <Show when={['json', 'yaml', 'toml'].includes(format())}>
        <StructuredArtifact content={content()} format={format()} />
      </Show>
      <Show when={format() === 'drawio'}>
        <DrawioArtifact content={content()} />
      </Show>
      <Show when={format() === 'pdf'}>
        <PdfArtifact src={props.rawSrc} name={props.artifact?.name} />
      </Show>
      <Show when={format() === 'docx'}>
        <DocxArtifact src={props.rawSrc} />
      </Show>
      <Show when={format() === 'xlsx'}>
        <XlsxArtifact src={props.rawSrc} />
      </Show>
      <Show when={format() === 'csv' || format() === 'tsv'}>
        <CsvArtifact content={content()} format={format()} />
      </Show>
      <Show when={format() === 'pptx'}>
        <PptxArtifact src={props.rawSrc} />
      </Show>
      <Show when={format() === 'html'}>
        <HtmlArtifact content={content()} name={props.artifact?.name} />
      </Show>
      <Show when={format() === 'text'}>
        <pre class="av-raw">{content()}</pre>
      </Show>
    </div>
  );
}
