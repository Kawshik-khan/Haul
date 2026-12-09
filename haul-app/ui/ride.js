'use strict';
// The ride bar, shared by the main window and the download windows.
// ------------------------------------------------------------ the ride bar
const RIDES = {
  pieces: ['▦', 'Pieces'], fluid: ['💧', 'Fluid'],
  boat: ['⛵', 'Boat', 'water', 'scaleX(-1)'], ship: ['🚢', 'Ship', 'water', 'scaleX(-1)'], horse: ['🐎', 'Horse', 'field', 'scaleX(-1)'],
  car: ['🚗', 'Car', 'road', 'scaleX(-1)'], bus: ['🚌', 'Bus', 'road', 'scaleX(-1)'], truck: ['🚚', 'Truck', 'road', 'scaleX(-1)'],
  rocket: ['🚀', 'Rocket', 'space', 'rotate(45deg)'], plane: ['✈️', 'Plane', 'sky', 'rotate(45deg)'],
};
const svgWave = (h, op) => `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='60' height='${h}'%3E%3Cpath d='M0 ${h / 2} Q15 0 30 ${h / 2} T60 ${h / 2} V${h} H0Z' fill='%23FFFFFF' fill-opacity='${op}'/%3E%3C/svg%3E")`;
function scene(kind, big) {
  const H = big ? 26 : 16, k = H / 26;
  const y = (v) => Math.round(v * k) + 'px';
  switch (kind) {
    case 'water': return { bg: 'linear-gradient(180deg,#BFE3FF 0%,#BFE3FF 32%,#4E9BE6 32%,#2F72C9 100%)', layer: svgWave(big ? 10 : 8, 0.4), size: `60px ${big ? 10 : 8}px`, pos: `0 ${y(5)}` };
    case 'road': return { bg: 'linear-gradient(180deg,#4A505C,#2A2E36)', layer: 'linear-gradient(90deg,#F2C14E 0 20px,transparent 20px)', size: '40px 2px', pos: `0 ${y(12)}` };
    case 'field': return { bg: 'linear-gradient(180deg,#CFEFFF 0%,#CFEFFF 38%,#7CC46A 38%,#5FA54F 100%)', layer: 'linear-gradient(90deg,transparent 0 13px,rgba(40,90,30,.5) 13px 15px,transparent 15px)', size: `20px ${y(9)}`, pos: `0 ${y(15)}` };
    case 'sky': return { bg: 'linear-gradient(180deg,#7DB8FF,#D7ECFF)', layer: `radial-gradient(ellipse 14px 5px at 30px ${y(8)},rgba(255,255,255,.95) 98%,transparent),radial-gradient(ellipse 18px 5px at 90px ${y(18)},rgba(255,255,255,.85) 98%,transparent)`, size: `120px ${H}px`, pos: '0 0' };
    case 'space': return { bg: 'linear-gradient(180deg,#0D1330,#27306B)', layer: `radial-gradient(circle 1.5px at 12px ${y(6)},#fff 98%,transparent),radial-gradient(circle 1px at 70px ${y(18)},#fff 98%,transparent),radial-gradient(circle 1px at 100px ${y(10)},#fff 98%,transparent)`, size: `120px ${H}px`, pos: '0 0' };
    default: return { bg: 'linear-gradient(180deg,#4C86FF 0%,#1F5EFF 55%,#1747D1 100%)', layer: svgWave(10, 0.28), size: '60px 10px', pos: '0 0' };
  }
}
function makeRide(big) {
  const el = document.createElement('div');
  el.className = 'ride' + (big ? ' big' : '');
  el.setAttribute('role', 'progressbar');
  el.setAttribute('aria-valuemin', '0'); el.setAttribute('aria-valuemax', '100');
  el.innerHTML = '<div class="clip"><div class="fill"><div class="layer"></div><div class="sheen"></div></div></div><div class="rider"><span class="bob"><span class="emo" aria-hidden="true"></span></span></div>';
  return el;
}
function bucket(mbps) {
  const b = [0.25, 0.5, 1, 2, 4, 8, 16, 32, 64];
  let r = b[0];
  for (const x of b) if (mbps >= x) r = x;
  return r;
}
function updateRide(el, o) {
  const look = o.look in RIDES ? o.look : 'boat';
  const R = RIDES[look];
  const rider = !!R[2];
  const sceneKind = rider && o.trail !== 'fluid' ? R[2] : 'fluid';
  const key = look + '|' + sceneKind;
  const fill = el.querySelector('.fill'), layer = el.querySelector('.layer'), rd = el.querySelector('.rider'), emo = el.querySelector('.emo');
  if (el.dataset.key !== key) {
    el.dataset.key = key;
    const sc = scene(sceneKind, el.classList.contains('big'));
    fill.style.background = sc.bg;
    layer.style.backgroundImage = sc.layer; layer.style.backgroundSize = sc.size; layer.style.backgroundPosition = sc.pos;
    rd.style.display = rider ? '' : 'none';
    emo.textContent = rider ? R[0] : '';
    emo.style.transform = R[3] || 'none';
  }
  const pct = Math.max(0, Math.min(100, o.pct));
  fill.style.width = pct.toFixed(2) + '%';
  rd.style.left = `max(-4px, calc(${pct.toFixed(2)}% - ${el.classList.contains('big') ? 30 : 22}px))`;
  el.setAttribute('aria-valuenow', Math.floor(pct));
  const mbps = bucket((o.bps || 0) / 1e6);
  if (el.dataset.b !== String(mbps)) {
    el.dataset.b = String(mbps);
    layer.style.animationDuration = Math.max(0.6, Math.min(12, 26 / mbps)).toFixed(2) + 's';
    el.querySelector('.bob').style.animationDuration = Math.max(0.22, Math.min(1.4, 5 / mbps)).toFixed(2) + 's';
  }
  el.classList.toggle('still', !o.moving);
  el.classList.toggle('failed', !!o.failed);
  el.classList.toggle('waiting', !!o.waiting);
}
function piecesHTML(pieces, big) {
  if (!pieces || !pieces.length) pieces = [{ w: 1, fill: 0 }];
  return `<div class="pieces" style="height:${big ? 16 : 12}px">${pieces.map((p) =>
    `<div class="pc${p.fill >= 1 ? ' full' : ''}" style="flex:${Math.max(p.w, 0.01)} 1 0"><i style="width:${(p.fill * 100).toFixed(1)}%"></i></div>`).join('')}</div>`;
}
