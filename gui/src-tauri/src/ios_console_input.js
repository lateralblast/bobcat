// bobcat: touch and soft keyboard for the HTML5 console on iOS (injected into the console page at document start)
// License: CC BY-NC-SA 4.0 (see LICENSE.md)
//
// Dell's and HPE's consoles listen for mouse and keyboard events. A finger gives neither, so:
//  - touch on the console picture (a canvas) becomes mouse events: tap = click, drag = press, move,
//    release, press and hold = right click, two fingers moving = mouse wheel
//  - a keyboard button (bottom right) opens the iOS keyboard on a hidden input; what is typed there is
//    sent to the console as key events, and a strip of keys iOS does not have (Esc, Tab, Ctrl, Alt,
//    arrows, Delete, F1-F12) sits above the keyboard
// Plain ES5 on purpose: Dell's page loads Prototype.js, which changes Array and Function methods.
(function () {
  if (window.__bobcatInput) return;
  window.__bobcatInput = true;
  var isTop = (window === window.top);

  // ---- key events (US layout), the same shape as the Paste script's ----
  var SHIFTED = '~!@#$%^&*()_+{}|:"<>?';
  var UNSHIFT = { '~': '`', '!': '1', '@': '2', '#': '3', '$': '4', '%': '5', '^': '6', '&': '7', '*': '8', '(': '9', ')': '0',
                  '_': '-', '+': '=', '{': '[', '}': ']', '|': '\\', ':': ';', '"': "'", '<': ',', '>': '.', '?': '/' };
  var PUNCT = { ' ': ['Space', 32], '-': ['Minus', 189], '=': ['Equal', 187], '[': ['BracketLeft', 219], ']': ['BracketRight', 221],
                '\\': ['Backslash', 220], ';': ['Semicolon', 186], "'": ['Quote', 222], ',': ['Comma', 188], '.': ['Period', 190],
                '/': ['Slash', 191], '`': ['Backquote', 192] };
  var SPECIAL = {
    Escape: ['Escape', 27], Tab: ['Tab', 9], Enter: ['Enter', 13], Backspace: ['Backspace', 8], Delete: ['Delete', 46],
    ArrowLeft: ['ArrowLeft', 37], ArrowUp: ['ArrowUp', 38], ArrowRight: ['ArrowRight', 39], ArrowDown: ['ArrowDown', 40],
    Home: ['Home', 36], End: ['End', 35], PageUp: ['PageUp', 33], PageDown: ['PageDown', 34],
    Insert: ['Insert', 45], CapsLock: ['CapsLock', 20]
  };
  // names the page's own on-screen keyboard uses
  var ALIAS = { Esc: 'Escape', Del: 'Delete', Up: 'ArrowUp', Down: 'ArrowDown', Left: 'ArrowLeft', Right: 'ArrowRight',
                PgUp: 'PageUp', PgDn: 'PageDown', Ins: 'Insert', Space: ' ' };
  var n;
  for (n = 1; n <= 12; n++) SPECIAL['F' + n] = ['F' + n, 111 + n];
  var MODS = {
    ctrl: { key: 'Control', code: 'ControlLeft', keyCode: 17 },
    alt: { key: 'Alt', code: 'AltLeft', keyCode: 18 },
    shift: { key: 'Shift', code: 'ShiftLeft', keyCode: 16 }
  };

  function charInfo(ch) {
    if (ch === '\n' || ch === '\r') return { key: 'Enter', code: 'Enter', keyCode: 13, shift: false };
    if (ch === '\t') return { key: 'Tab', code: 'Tab', keyCode: 9, shift: false };
    var shift = SHIFTED.indexOf(ch) >= 0 || (ch >= 'A' && ch <= 'Z');
    var base = SHIFTED.indexOf(ch) >= 0 ? UNSHIFT[ch] : ch.toLowerCase();
    if (base >= 'a' && base <= 'z') return { key: ch, code: 'Key' + base.toUpperCase(), keyCode: base.toUpperCase().charCodeAt(0), shift: shift };
    if (base >= '0' && base <= '9') return { key: ch, code: 'Digit' + base, keyCode: base.charCodeAt(0), shift: shift };
    if (PUNCT[base]) return { key: ch, code: PUNCT[base][0], keyCode: PUNCT[base][1], shift: shift };
    return null;
  }
  function specialInfo(name) {
    var s = SPECIAL[name];
    return s ? { key: name, code: s[0], keyCode: s[1], shift: false } : null;
  }

  // iLO binds its handler on the canvas rc_video, Dell's on the window
  function sink() { return document.getElementById('rc_video') || window; }
  function fire(type, o, mods) {
    var e = new KeyboardEvent(type, { key: o.key, code: o.code, bubbles: true, cancelable: true,
      shiftKey: !!(o.shift || (mods && mods.shift)), ctrlKey: !!(mods && mods.ctrl), altKey: !!(mods && mods.alt) });
    Object.defineProperty(e, 'keyCode', { get: function () { return o.keyCode; } });
    Object.defineProperty(e, 'which', { get: function () { return o.keyCode; } });
    e.__bobcat = true;
    sink().dispatchEvent(e);
  }
  // one key press with the held modifiers (latched Ctrl/Alt, and Shift for capitals and symbols)
  function press(o, latched) {
    var held = [];
    if (latched.ctrl) held.push(MODS.ctrl);
    if (latched.alt) held.push(MODS.alt);
    if (o.shift) held.push(MODS.shift);
    var mods = { ctrl: !!latched.ctrl, alt: !!latched.alt, shift: !!o.shift };
    var i;
    for (i = 0; i < held.length; i++) fire('keydown', held[i], mods);
    fire('keydown', o, mods);
    fire('keypress', o, mods);
    fire('keyup', o, mods);
    for (i = held.length - 1; i >= 0; i--) fire('keyup', held[i], mods);
  }

  // the page's own on-screen keyboard (bobcat) calls this through html5_osk_key: a named key or a character
  window.__bobcatKey = function (name, ch, ctrl, alt, shift) {
    var o = null;
    if (name) {
      name = ALIAS[name] || name;
      o = name === ' ' ? charInfo(' ') : specialInfo(name);
      if (o && shift) o.shift = true;
    } else if (ch) {
      o = charInfo(ch);
    }
    if (o) press(o, { ctrl: !!ctrl, alt: !!alt });
  };

  // ---- touch on the picture becomes mouse events ----
  var mode = 'none';          // none, pending, drag, long, scroll, done
  var timer = null, sx = 0, sy = 0, lx = 0, ly = 0, el = null, scrollY = 0, scrollAcc = 0;

  function mouse(type, x, y, button, buttons) {
    var target = el || document.elementFromPoint(x, y);
    if (!target) return;
    target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, view: window, clientX: x, clientY: y,
      screenX: x, screenY: y, button: button, buttons: buttons }));
  }
  function wheel(x, y, dy) {
    var target = el || document.elementFromPoint(x, y);
    if (!target) return;
    target.dispatchEvent(new WheelEvent('wheel', { bubbles: true, cancelable: true, view: window, clientX: x, clientY: y,
      deltaX: 0, deltaY: dy, deltaMode: 0 }));
  }
  function release() {
    if (timer) { clearTimeout(timer); timer = null; }
    if (mode === 'drag') mouse('mouseup', lx, ly, 0, 0);
    mode = 'none';
    el = null;
  }
  function isPicture(t) { return t && t.tagName === 'CANVAS'; }

  function onStart(e) {
    if (e.touches.length >= 2 && (el || isPicture(e.target))) {
      var was = mode;
      release();
      el = e.target;
      mode = 'scroll';
      scrollY = (e.touches[0].clientY + e.touches[1].clientY) / 2;
      scrollAcc = 0;
      e.preventDefault();
      return;
    }
    if (e.touches.length !== 1 || !isPicture(e.target)) return;
    e.preventDefault();
    release();
    el = e.target;
    var t = e.touches[0];
    sx = lx = t.clientX; sy = ly = t.clientY;
    mode = 'pending';
    mouse('mousemove', sx, sy, 0, 0);
    timer = setTimeout(function () {
      timer = null;
      if (mode !== 'pending') return;
      mode = 'long';
      mouse('mousedown', sx, sy, 2, 2);
      mouse('mouseup', sx, sy, 2, 0);
      mouse('contextmenu', sx, sy, 2, 0);
    }, 500);
  }
  function onMove(e) {
    if (mode === 'none') return;
    e.preventDefault();
    if (mode === 'scroll' && e.touches.length >= 2) {
      var y = (e.touches[0].clientY + e.touches[1].clientY) / 2;
      scrollAcc += scrollY - y;     // fingers moving up scroll down
      scrollY = y;
      while (scrollAcc >= 24) { wheel(lx, ly, 100); scrollAcc -= 24; }
      while (scrollAcc <= -24) { wheel(lx, ly, -100); scrollAcc += 24; }
      return;
    }
    if (e.touches.length !== 1) return;
    var t = e.touches[0];
    lx = t.clientX; ly = t.clientY;
    if (mode === 'pending' && Math.abs(lx - sx) + Math.abs(ly - sy) > 8) {
      if (timer) { clearTimeout(timer); timer = null; }
      mode = 'drag';
      mouse('mousedown', sx, sy, 0, 1);
    }
    if (mode === 'drag') mouse('mousemove', lx, ly, 0, 1);
  }
  function onEnd(e) {
    if (mode === 'none') return;
    e.preventDefault();
    if (e.touches.length > 0 && mode === 'scroll') return;
    if (mode === 'pending') {
      if (timer) { clearTimeout(timer); timer = null; }
      mouse('mousedown', sx, sy, 0, 1);
      mouse('mouseup', sx, sy, 0, 0);
      mode = 'none';
      el = null;
      return;
    }
    release();
  }
  document.addEventListener('touchstart', onStart, { passive: false, capture: true });
  document.addEventListener('touchmove', onMove, { passive: false, capture: true });
  document.addEventListener('touchend', onEnd, { passive: false, capture: true });
  document.addEventListener('touchcancel', function (e) { release(); }, { passive: false, capture: true });

  if (!isTop) return;

  // ---- soft keyboard: a button, a hidden input and a strip of extra keys ----
  var SENTINEL = '​';
  var latched = { ctrl: false, alt: false };
  var input = null, bar = null, button = null, shown = false, ctrlBtn = null, altBtn = null;

  function clearLatches() {
    latched.ctrl = latched.alt = false;
    if (ctrlBtn) ctrlBtn.className = '';
    if (altBtn) altBtn.className = '';
  }
  function typeChar(ch) {
    var o = charInfo(ch);
    if (o) { press(o, latched); clearLatches(); }
  }
  function resetInput() {
    input.value = SENTINEL;
    try { input.setSelectionRange(1, 1); } catch (e) {}
  }
  function place() {
    if (!bar) return;
    var vv = window.visualViewport;
    var top = vv ? vv.offsetTop + vv.height : window.innerHeight;
    var left = vv ? vv.offsetLeft : 0;
    var width = vv ? vv.width : window.innerWidth;
    bar.style.left = left + 'px';
    bar.style.width = width + 'px';
    bar.style.top = (top - bar.offsetHeight) + 'px';
    button.style.left = (left + width - 58) + 'px';
    button.style.top = (top - (shown ? bar.offsetHeight + 54 : 96)) + 'px';
  }
  function setShown(on) {
    shown = on;
    bar.style.display = on ? 'flex' : 'none';
    if (on) { resetInput(); input.focus(); } else { input.blur(); clearLatches(); }
    place();
  }

  function tap(node, action) {
    // taps must not take the focus off the input (that would close the keyboard)
    node.addEventListener('mousedown', function (e) { e.preventDefault(); }, true);
    node.addEventListener('touchstart', function (e) { e.preventDefault(); e.stopPropagation(); }, { passive: false, capture: true });
    node.addEventListener('touchend', function (e) { e.preventDefault(); e.stopPropagation(); action(); }, { passive: false, capture: true });
    node.addEventListener('click', function (e) { e.preventDefault(); action(); }, true);
  }

  function build() {
    if (!document.body || document.getElementById('bobcat-kbd-button')) return;
    var style = document.createElement('style');
    style.textContent =
      'canvas { touch-action: none; -webkit-user-select: none; user-select: none; -webkit-touch-callout: none; }' +
      '#bobcat-kbd-button { position: fixed; z-index: 2147483647; width: 46px; height: 46px; border-radius: 23px; border: 1px solid #888;' +
      ' background: rgba(30,30,40,.78); color: #fff; font: 22px -apple-system, sans-serif; line-height: 44px; text-align: center; user-select: none; -webkit-user-select: none; }' +
      '#bobcat-kbd-bar { position: fixed; z-index: 2147483647; display: none; box-sizing: border-box; padding: 6px 8px; gap: 6px; overflow-x: auto;' +
      ' background: rgba(30,30,40,.92); -webkit-overflow-scrolling: touch; }' +
      '#bobcat-kbd-bar span { flex: none; min-width: 44px; height: 38px; padding: 0 10px; box-sizing: border-box; border-radius: 7px; border: 1px solid #777;' +
      ' background: #3a3a4c; color: #fff; font: 15px -apple-system, sans-serif; line-height: 36px; text-align: center; user-select: none; -webkit-user-select: none; }' +
      '#bobcat-kbd-bar span.on { background: #3b7ddd; border-color: #6cf; }' +
      '#bobcat-kbd-input { position: fixed; left: 0; top: 0; width: 1px; height: 1px; opacity: 0.01; font-size: 16px; border: 0; padding: 0; }';
    document.head.appendChild(style);

    input = document.createElement('input');
    input.id = 'bobcat-kbd-input';
    input.setAttribute('autocapitalize', 'off');
    input.setAttribute('autocorrect', 'off');
    input.setAttribute('autocomplete', 'off');
    input.setAttribute('spellcheck', 'false');
    input.setAttribute('enterkeyhint', 'enter');
    document.body.appendChild(input);

    button = document.createElement('div');
    button.id = 'bobcat-kbd-button';
    button.textContent = '⌨';
    document.body.appendChild(button);
    tap(button, function () { setShown(!shown); });

    bar = document.createElement('div');
    bar.id = 'bobcat-kbd-bar';
    var keys = [['Esc', 'Escape'], ['Tab', 'Tab'], ['Ctrl', 'ctrl'], ['Alt', 'alt'], ['←', 'ArrowLeft'], ['↑', 'ArrowUp'],
                ['↓', 'ArrowDown'], ['→', 'ArrowRight'], ['Del', 'Delete'], ['Home', 'Home'], ['End', 'End'],
                ['PgUp', 'PageUp'], ['PgDn', 'PageDown']];
    for (n = 1; n <= 12; n++) keys.push(['F' + n, 'F' + n]);
    var i;
    for (i = 0; i < keys.length; i++) {
      (function (label, name) {
        var b = document.createElement('span');
        b.textContent = label;
        bar.appendChild(b);
        if (name === 'ctrl' || name === 'alt') {
          if (name === 'ctrl') ctrlBtn = b; else altBtn = b;
          tap(b, function () { latched[name] = !latched[name]; b.className = latched[name] ? 'on' : ''; });
        } else {
          tap(b, function () { press(specialInfo(name), latched); clearLatches(); });
        }
      })(keys[i][0], keys[i][1]);
    }
    document.body.appendChild(bar);

    // what is typed on the soft keyboard arrives as input events
    input.addEventListener('input', function (e) {
      var t = e.inputType || '';
      if (t === 'insertText' || t === 'insertReplacementText' || t === 'insertFromPaste' || t === 'insertFromDrop') {
        var data = e.data || '', j;
        if (!data) {
          // some keyboards give no data: whatever follows the sentinel
          data = input.value.replace(SENTINEL, '');
        }
        for (j = 0; j < data.length; j++) typeChar(data.charAt(j));
      } else if (t === 'insertLineBreak' || t === 'insertParagraph') {
        press(specialInfo('Enter'), latched);
        clearLatches();
      } else if (t.indexOf('delete') === 0) {
        press(specialInfo('Backspace'), latched);
      }
      resetInput();
    });
    // keys of a hardware keyboard while the input has the focus: the page must not also see the real event
    window.addEventListener('keydown', function (e) {
      if (e.target !== input || e.__bobcat) return;
      var name = e.key;
      if (SPECIAL[name] || e.ctrlKey || e.altKey || e.metaKey) {
        e.preventDefault();
        var o = SPECIAL[name] ? specialInfo(name) : (name && name.length === 1 ? charInfo(name) : null);
        if (o) press(o, { ctrl: latched.ctrl || e.ctrlKey, alt: latched.alt || e.altKey });
        clearLatches();
      }
      e.stopImmediatePropagation();
    }, true);
    window.addEventListener('keyup', function (e) { if (e.target === input && !e.__bobcat) e.stopImmediatePropagation(); }, true);
    window.addEventListener('keypress', function (e) { if (e.target === input && !e.__bobcat) e.stopImmediatePropagation(); }, true);

    input.addEventListener('blur', function () { if (shown) setShown(false); });
    if (window.visualViewport) {
      window.visualViewport.addEventListener('resize', place);
      window.visualViewport.addEventListener('scroll', place);
    }
    window.addEventListener('resize', place);
    place();
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', build);
  else build();
  // the console page may rebuild its body: make sure the button comes back
  setInterval(build, 2000);
})();
