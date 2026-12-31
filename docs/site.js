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

const jobs = [['Parse Markdown',48,24], ['Render pages',48,63], ['Index search',16,82]];
let t = 36;
let playing = !matchMedia('(prefers-reduced-motion: reduce)').matches;
let log = false;
function draw() {
  const screen = el('screen');
  screen.replaceChildren();
  el('play').textContent = playing ? 'Ⅱ Pause' : '▶ Play';
  el('tty').setAttribute('aria-pressed',String(!log));
  el('ci').setAttribute('aria-pressed',String(log));
  if (log) {
    const records = jobs.flatMap(([label,total,duration]) =>
      [0, .25, .5, .75, 1].map(f => ({
        tick: Math.ceil(f * duration),
        line: label + '  ' + (f === 1 ? 'done' : total * f + '/' + total)
      }))
    ).sort((a,b) => a.tick - b.tick);
    for (const record of records.filter(r => r.tick <= t).slice(-3)) {
      const row = document.createElement('div');
      row.textContent = '+' + (record.tick * .12).toFixed(1) + 's  ' + record.line;
      screen.append(row);
    }
    return;
  }
  for (const [label,total,duration] of jobs) {
    const count = Math.min(total,Math.floor(t * total / duration));
    const row = document.createElement('div');
    {
      row.className = 'job';
      const icon = document.createElement('span');
      icon.className = 'icon';
      icon.textContent = count === total ? '✓' : ['◜','◝','◞','◟'][t % 4];
      const bar = document.createElement('span');
      bar.className = 'bar';
      const fill = document.createElement('i');
      fill.style.width = count * 100 / total + '%';
      bar.append(fill);
      const fraction = document.createElement('span');
      fraction.textContent = count + '/' + total;
      row.append(icon,label,bar,fraction);
    }
    screen.append(row);
  }
}
el('play').onclick = () => {playing = !playing; draw();};
el('tty').onclick = () => {log = false; draw();};
el('ci').onclick = () => {log = true; draw();};
draw();
setInterval(() => {
  if (!playing || document.hidden || el('screen').getBoundingClientRect().bottom < 0) return;
  t = (t+1)%100;
  draw();
},120);
