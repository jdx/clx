const el = id => document.getElementById(id);
const theme = el('theme');
theme.hidden = false;
try {
  document.documentElement.classList.toggle('light', localStorage.getItem('theme') === 'light');
} catch {}
theme.onclick = () => {
  const light = document.documentElement.classList.toggle('light');
  try { localStorage.setItem('theme', light ? 'light' : 'dark'); } catch {}
};
const menu = el('menu');
function toggle(open) {
  menu.setAttribute('aria-expanded', String(open));
  el('nav').classList.toggle('open', open);
}
menu.onclick = () => toggle(!el('nav').classList.contains('open'));
el('nav').onclick = () => toggle(false);
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && el('nav').classList.contains('open')) {
    toggle(false);
    menu.focus();
  }
});
const links = [...document.querySelectorAll('nav a[href^="#"]')];
function highlight() {
  const end = window.scrollY + innerHeight >= document.documentElement.scrollHeight - 4;
  const current = end ? links.at(-1) : links.findLast(a => document.querySelector(a.hash).getBoundingClientRect().top <= 140) || links[0];
  for (const a of links) {
    if (a === current) a.setAttribute('aria-current','location');
    else a.removeAttribute('aria-current');
  }
}
window.addEventListener('scroll',highlight,{passive:true});
for (const pre of document.querySelectorAll('pre')) {
  const code = pre.querySelector('code');
  const text = code.textContent;
  const head = document.createElement('div');
  head.className = 'codebar';
  head.textContent = pre.dataset.lang;
  const copy = document.createElement('button');
  copy.textContent = 'Copy';
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(text);
      copy.textContent = 'Copied!';
    } catch {
      const selection = window.getSelection();
      selection.selectAllChildren(code);
      copy.textContent = 'Selected';
    }
    setTimeout(() => copy.textContent = 'Copy',1600);
  };
  head.append(copy);
  pre.prepend(head);
  if (['src/main.rs','Rust','Cargo.toml'].includes(pre.dataset.lang)) {
    code.replaceChildren();
    for (const token of text.split(/("[^"]*"|\b(?:use|let|fn|for|in|Some|false|true)\b)/g)) {
      if (token.startsWith('"') || /^(use|let|fn|for|in|Some|false|true)$/.test(token)) {
        const span = document.createElement('span');
        span.className = token.startsWith('"') ? 'str' : 'kw';
        span.textContent = token;
        code.append(span);
      } else code.append(token);
    }
  }
}
highlight();

// CLI output captured by scripts/record.py. Render as text, never as HTML.
let mode = 'terminal';
let run = recordings[0];
let t = 30;
let playing = false;
const screenEl = el('screen');
const stamp = s => Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0');
const endTime = () => run.frames.at(-1)[0];

function draw() {
  const terminal = mode === 'terminal';
  const frame = run.frames.findLast(([time]) => time <= t);
  const lines = terminal ? frame[screenEl.clientWidth < 550 ? 2 : 1]
    : run[mode].filter(([time]) => time <= t).slice(-4).map(([, line]) => line);
  screenEl.classList.toggle('log', !terminal);
  screenEl.replaceChildren();
  for (const line of lines) {
    const row = document.createElement('div');
    for (const token of line.split(/(━+|─+|[✓◜◝◞◟×]|\bfailed\b|\bwaiting\b|idle \d+s)/u)) {
      const part = document.createElement('span');
      part.textContent = token;
      if (/^[✓◜◝◞◟━]/u.test(token)) part.className = 'success';
      if (token.startsWith('─')) part.className = 'track';
      if (/^(?:waiting|idle)/.test(token)) part.className = 'wait';
      if (/^(?:failed|×)/u.test(token)) part.className = 'failure';
      row.append(part);
    }
    screenEl.append(row);
  }
  screenEl.scrollTop = screenEl.scrollHeight;
  el('command').textContent = 'clx demo ' + run.name + (terminal ? '' : ' --format ' + mode);
  el('play').textContent = playing ? 'Ⅱ Pause' : t === endTime() ? '↻ Replay' : '▶ Play';
  el('seek').value = t;
  el('clock').textContent = stamp(t) + ' / ' + stamp(endTime());
  el('seek').setAttribute('aria-valuetext', el('clock').textContent);
}
el('scenario').onchange = event => {
  run = recordings[Number(event.target.value)];
  playing = false;
  t = run.name === 'fleet' ? 30 : 9;
  el('seek').max = endTime();
  el('jump').textContent = run.name === 'fleet' ? 'Jump to the stall' : 'Jump to the failure';
  draw();
};
for (const id of ['terminal', 'ci', 'agent']) {
  el(id).onclick = () => {
    el(mode).setAttribute('aria-pressed', 'false');
    mode = id;
    el(mode).setAttribute('aria-pressed', 'true');
    draw();
  };
}
el('jump').onclick = () => {
  t = run.name === 'fleet' ? 60 : endTime();
  playing = false;
  draw();
};
el('play').onclick = () => {
  if (t === endTime()) t = 0;
  playing = !playing;
  draw();
};
el('seek').oninput = event => {
  playing = false;
  t = Number(event.target.value);
  draw();
};
new ResizeObserver(draw).observe(screenEl);
draw();
setInterval(() => {
  if (!playing || document.hidden || screenEl.getBoundingClientRect().bottom < 0) return;
  t = Math.min(endTime(), t + (run.name === 'fleet' ? 3 : 1));
  if (t === endTime()) playing = false;
  draw();
}, 400);
