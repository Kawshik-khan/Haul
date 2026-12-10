// The ride bar from the Haul app: the rider leads, the scene trails behind, and both move as
// fast as the download.
const RIDES = {
  pieces: ['▦', 'Pieces'], fluid: ['💧', 'Fluid'],
  boat: ['⛵', 'Boat', 'water', 'scaleX(-1)', 'sailing'], ship: ['🚢', 'Ship', 'water', 'scaleX(-1)', 'steaming'],
  horse: ['🐎', 'Horse', 'field', 'scaleX(-1)', 'galloping'], car: ['🚗', 'Car', 'road', 'scaleX(-1)', 'driving'],
  bus: ['🚌', 'Bus', 'road', 'scaleX(-1)', 'rolling'], truck: ['🚚', 'Truck', 'road', 'scaleX(-1)', 'hauling'],
  rocket: ['🚀', 'Rocket', 'space', 'rotate(45deg)', 'flying'], plane: ['✈️', 'Plane', 'sky', 'rotate(45deg)', 'flying'],
};
const wave = (h, op) => `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='60' height='${h}'%3E%3Cpath d='M0 ${h / 2} Q15 0 30 ${h / 2} T60 ${h / 2} V${h} H0Z' fill='%23FFFFFF' fill-opacity='${op}'/%3E%3C/svg%3E")`;
function rideScene(kind) {
  switch (kind) {
    case 'water': return { bg: 'linear-gradient(180deg,#BFE3FF 0%,#BFE3FF 30%,#4E9BE6 30%,#2F72C9 100%)', layer: wave(8, 0.4), size: '60px 8px', pos: '0 3px' };
    case 'road': return { bg: 'linear-gradient(180deg,#4A505C,#2A2E36)', layer: 'linear-gradient(90deg,#F2C14E 0 20px,transparent 20px)', size: '40px 2px', pos: '0 6px' };
    case 'field': return { bg: 'linear-gradient(180deg,#CFEFFF 0%,#CFEFFF 38%,#7CC46A 38%,#5FA54F 100%)', layer: 'linear-gradient(90deg,transparent 0 13px,rgba(40,90,30,.5) 13px 15px,transparent 15px)', size: '20px 5px', pos: '0 8px' };
    case 'sky': return { bg: 'linear-gradient(180deg,#7DB8FF,#D7ECFF)', layer: 'radial-gradient(ellipse 14px 4px at 30px 4px,rgba(255,255,255,.95) 98%,transparent),radial-gradient(ellipse 18px 4px at 90px 10px,rgba(255,255,255,.85) 98%,transparent)', size: '120px 14px', pos: '0 0' };
    case 'space': return { bg: 'linear-gradient(180deg,#0D1330,#27306B)', layer: 'radial-gradient(circle 1.5px at 12px 4px,#fff 98%,transparent),radial-gradient(circle 1px at 70px 10px,#fff 98%,transparent),radial-gradient(circle 1px at 100px 6px,#fff 98%,transparent)', size: '120px 14px', pos: '0 0' };
    default: return { bg: 'linear-gradient(180deg,#4C86FF 0%,#1F5EFF 55%,#1747D1 100%)', layer: wave(10, 0.28), size: '60px 10px', pos: '0 0' };
  }
}
function drawRide(host, o) {
  const look = o.look in RIDES ? o.look : 'boat';
  const pct = Math.max(0, Math.min(100, o.pct));
  if (look === 'pieces') {
    host.dataset.key = 'pieces';
    host.innerHTML = `<div class="pieces" role="progressbar" aria-label="${String(o.label ?? "").replace(/[&<>"]/g, (c) => "&#" + c.charCodeAt(0) + ";")}" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.floor(pct)}">${
      Array.from({ length: 12 }, (_, i) => `<i><b style="width:${Math.max(0, Math.min(1, pct / 100 * 12 - i)) * 100}%"></b></i>`).join('')}</div>`;
    return;
  }
  const R = RIDES[look];
  const rider = !!R[2];
  const sceneKind = rider && o.trail !== 'fluid' ? R[2] : 'fluid';
  const key = look + '|' + sceneKind;
  let el = host.querySelector('.ride');
  if (!el || host.dataset.key !== key) {
    host.dataset.key = key;
    const sc = rideScene(sceneKind);
    host.innerHTML = `<div class="ride" role="progressbar" aria-valuemin="0" aria-valuemax="100"><div class="clip"><div class="fill" style="background:${sc.bg}"><div class="layer" style="background-image:${sc.layer.replace(/"/g, "'")};background-size:${sc.size};background-position:${sc.pos}"></div></div></div>${
      rider ? `<div class="rider"><span class="bob"><span class="emo" aria-hidden="true" style="transform:${R[3]}">${R[0]}</span></span></div>` : ''}</div>`;
    el = host.querySelector('.ride');
  }
  el.setAttribute('aria-label', o.label);
  el.setAttribute('aria-valuenow', Math.floor(pct));
  el.querySelector('.fill').style.width = pct.toFixed(1) + '%';
  const rd = el.querySelector('.rider');
  if (rd) rd.style.left = `max(-4px, calc(${pct.toFixed(1)}% - 22px))`;
  const mbps = Math.max(0.25, (o.bps || 0) / 1e6);
  el.querySelector('.layer').style.animationDuration = Math.max(0.6, Math.min(12, 26 / mbps)).toFixed(2) + 's';
  const bob = el.querySelector('.bob');
  if (bob) bob.style.animationDuration = Math.max(0.22, Math.min(1.4, 5 / mbps)).toFixed(2) + 's';
  el.classList.toggle('still', !o.moving);
}
