const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];

const theme = $('#theme');
const root = document.documentElement;
function syncTheme() {
  const dark = root.dataset.palette === 'aurora';
  theme.setAttribute('aria-checked', dark);
  theme.title = dark ? 'Switch to Golden Hour (light)' : 'Switch to Aurora (dark)';
  $('meta[name="theme-color"]').content = getComputedStyle(root).getPropertyValue('--sky').trim();
}
syncTheme();
theme.hidden = false;
theme.onclick = () => {
  root.dataset.palette = root.dataset.palette === 'aurora' ? 'golden' : 'aurora';
  syncTheme();
  try { localStorage.setItem('pathweft.palette', root.dataset.palette); } catch { /* Session only. */ }
};

function menu(open) {
  $('.hamburger').setAttribute('aria-expanded', open);
  $('#navigation').classList.toggle('open', open);
}
$('.hamburger').onclick = () => menu(!$('#navigation').classList.contains('open'));
document.addEventListener('click', event => {
  if (!event.target.closest('.hamburger')) menu(false);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('#navigation').classList.contains('open')) {
    menu(false);
    $('.hamburger').focus();
  }
});

// The drawing is a local illustration, with two possible routes and no radio access.
function lake() {
  const phone = $('#sender');
  const laptop = $('#friend');
  const packet = $('.packet');
  const status = $('#status');
  const initial = status.innerHTML;
  const reducesMotion = matchMedia('(prefers-reduced-motion: reduce)');
  const routes = [
    { relay: $('#relay'), path: $('#ridge'), name: 'Hill relay', add: 'Add a device' },
    { relay: $('#second'), path: $('#shore'), name: 'Lake relay', add: 'Add another route' }
  ];
  const online = device => device.getAttribute('aria-pressed') === 'true';
  const placed = device => device.hasAttribute('aria-pressed');
  const toggle = device => device.setAttribute('aria-pressed', !online(device));
  let frame;

  function draw() {
    const started = placed(routes[0].relay);
    $('#restart').hidden = !started && online(laptop);
    routes[1].relay.hidden = !started;
    laptop.querySelector('.name').textContent = online(laptop) ? 'Maya’s laptop' : 'Maya offline';
    for (const {relay, path, name, add} of routes) {
      const exists = placed(relay);
      const label = !exists ? add : online(relay) ? name : `${name} off`;
      relay.classList.toggle('add', !exists);
      relay.querySelector('.name').textContent = label;
      relay.querySelector('use').setAttribute('href', exists ? '#phone' : '#plus');
      relay.setAttribute('aria-label', exists ? name : add);
      relay.title = exists ? `Turn ${name} ${online(relay) ? 'off' : 'on'}` : add;
      const line = $(`#${path.id}-line`);
      line.toggleAttribute('hidden', relay.hidden || (path.id === 'shore' && !exists));
      line.classList.toggle('connected', online(relay) && online(laptop));
    }
    laptop.title = online(laptop) ? 'Take Maya offline' : 'Bring Maya back online';
    phone.title = 'Send again';
  }

  function clearDelivery() {
    cancelAnimationFrame(frame);
    packet.hidden = true;
    packet.classList.remove('receipt');
    packet.querySelector('use').setAttribute('href', '#mail');
    phone.querySelector('.bubble').hidden = false;
    laptop.querySelector('.bubble').hidden = true;
    phone.classList.remove('confirmed');
    for (const {path} of routes) $(`#${path.id}-line`).classList.remove('active');
    draw();
  }

  function deliver() {
    clearDelivery();
    if (!online(laptop)) {
      status.textContent = 'Maya is offline. Select her laptop to bring it back online.';
      return;
    }
    const route = routes.find(({relay}) => online(relay));
    if (!route) {
      status.textContent = placed(routes[0].relay)
        ? 'No path to Maya. Switch on a relay to reconnect.'
        : 'Your note is waiting. Select + to add a device within reach of both of you.';
      return;
    }
    const {path, name} = route;
    $(`#${path.id}-line`).classList.add('active');
    phone.querySelector('.bubble').hidden = true;
    function done() {
      packet.hidden = true;
      phone.classList.add('confirmed');
      laptop.querySelector('.bubble').hidden = false;
      if (routes.every(({relay}) => online(relay))) {
        status.textContent = 'Two paths available. Switch the hill relay off to try the other one.';
      } else if (path.id === 'shore') {
        status.textContent = 'Delivered. The lake relay carried the message and the receipt.';
      } else {
        status.textContent = 'Delivered! You just built a network with three devices.';
      }
    }
    if (reducesMotion.matches) {
      done();
      return;
    }
    status.textContent = `Sending the sealed note via the ${name.toLowerCase()}…`;
    const length = path.getTotalLength();
    const start = performance.now();
    let returning = false;
    // Use the same SVG curve in both directions. Percentages keep the packet
    // aligned with the responsive diagram, even during a resize.
    function move(now) {
      const elapsed = now - start;
      if (elapsed >= 2800) {
        done();
        return;
      }
      if (!returning && elapsed >= 1450) {
        returning = true;
        laptop.querySelector('.bubble').hidden = false;
        status.textContent = 'Maya’s laptop got the note. A receipt is on its way back.';
        packet.querySelector('use').setAttribute('href', '#check');
        packet.classList.add('receipt');
      }
      const progress = returning ? Math.min(1, (2800 - elapsed) / 1100) : elapsed / 1450;
      const point = path.getPointAtLength(length * progress);
      packet.style.left = `${point.x / 10}%`;
      packet.style.top = `${point.y / 4}%`;
      packet.hidden = false;
      frame = requestAnimationFrame(move);
    }
    frame = requestAnimationFrame(move);
  }

  for (const device of [...routes.map(r => r.relay), laptop]) {
    device.onclick = () => {
      toggle(device);
      deliver();
    };
  }
  phone.onclick = deliver;
  $('#restart').onclick = () => {
    for (const {relay} of routes) relay.removeAttribute('aria-pressed');
    laptop.setAttribute('aria-pressed', 'true');
    clearDelivery();
    status.innerHTML = initial;
    routes[0].relay.focus({preventScroll: true});
  };
  draw();
}
lake();

const captions = ['Encrypted on your phone', 'Forwarded by the relay', 'Confirmed by Maya’s laptop'];
all('.explanations details').forEach((details, i) => {
  details.ontoggle = () => {
    if (!details.open) return;
    $('.stack').dataset.stage = i;
    $('.stack figcaption').textContent = `0${i+1}  /  ${captions[i]}`;
  };
});

const demos = {
  relay: ['demo.py', $('#look-for').textContent],
  discovery: ['discovery_demo.py', 'Look for delivery in both directions with zero manual routes. Each process starts with only its immediate neighbours.'],
  mailbox: ['mailbox_demo.py --discovered', 'Watch a sealed copy survive a mailbox restart. The recipient collects it over two links and sends back a receipt.']
};
function selectDemo(name) {
  for (const btn of all('[data-demo]')) btn.setAttribute('aria-pressed', btn.dataset.demo === name);
  $('#command').textContent = `python3 scripts/${demos[name][0]}`;
  $('#look-for').textContent = demos[name][1];
  $('#copy span').textContent = 'Copy';
}
for (const btn of all('[data-demo]')) btn.onclick = () => selectDemo(btn.dataset.demo);
function setupVisibility() {
  $('#setup').hidden = $('#cloned').checked;
  $('#copy span').textContent = 'Copy';
}
$('#cloned').onchange = setupVisibility;
setupVisibility();
let timer;
$('#copy').onclick = async () => {
  clearTimeout(timer);
  const code = $('#cloned').checked ? $('#command') : $('code');
  try {
    await navigator.clipboard.writeText(code.textContent);
    $('#copy span').textContent = 'Copied';
  } catch {
    window.getSelection().selectAllChildren(code);
    $('#copy span').textContent = 'Selected — use Copy';
  }
  timer = setTimeout(() => { $('#copy span').textContent = 'Copy'; }, 2800);
};
for (const button of all('[data-popup]')) {
  button.onclick = () => document.getElementById(button.dataset.popup).showModal();
}
for (const link of all('[data-try]')) {
  link.onclick = () => {
    selectDemo(link.dataset.try);
    link.closest('dialog').close();
    $(`[data-demo="${link.dataset.try}"]`).focus({preventScroll:true});
  };
}
for (const dialog of all('dialog')) {
  dialog.onclick = event => {
    if (event.target !== dialog) return;
    const box = dialog.getBoundingClientRect();
    if (event.clientX < box.left || event.clientX > box.right ||
        event.clientY < box.top || event.clientY > box.bottom) dialog.close();
  };
}
