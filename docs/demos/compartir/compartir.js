/* Compartir — ayudas comunes. Script clásico: file:// no carga módulos. */
(function (global) {
  "use strict";

  var reducedMotion = typeof matchMedia === "function" &&
    matchMedia("(prefers-reduced-motion: reduce)").matches;

  function theme(init) {
    var root = document.documentElement;
    var dark = init != null ? init
      : (global.location && global.location.hash.indexOf("oscuro") >= 0);
    if (init == null) {
      try {
        var saved = localStorage.getItem("compartir-theme");
        if (saved === "dark") dark = true;
        else if (saved === "light") dark = false;
      } catch (e) { /* file:// puede no tener localStorage */ }
    }
    root.dataset.theme = dark ? "dark" : "light";
    return {
      toggle: function () {
        var next = root.dataset.theme !== "dark";
        root.dataset.theme = next ? "dark" : "light";
        try { localStorage.setItem("compartir-theme", next ? "dark" : "light"); } catch (e) {}
        return next;
      },
      get dark() { return root.dataset.theme === "dark"; }
    };
  }

  /* Resorte 1D: integrador semi-implícito. Para lo que se arrastra. */
  function spring(opts) {
    var x = opts.from == null ? 0 : opts.from;
    var v = 0, target = x;
    var k = opts.stiffness == null ? 170 : opts.stiffness;
    var d = opts.damping == null ? 22 : opts.damping;
    var live = true, raf = 0, last = 0;
    function step(now) {
      if (!live) return;
      var dt = Math.min(0.032, last ? (now - last) / 1000 : 0.016);
      last = now;
      if (reducedMotion) { x = target; v = 0; }
      else {
        var f = -k * (x - target) - d * v;
        v += f * dt; x += v * dt;
        if (Math.abs(x - target) < 0.05 && Math.abs(v) < 0.05) { x = target; v = 0; }
      }
      if (opts.onUpdate) opts.onUpdate(x);
      if (x !== target || v !== 0) raf = requestAnimationFrame(step);
      else { raf = 0; if (opts.onRest) opts.onRest(); }
    }
    function kick() { if (!raf && live) { last = 0; raf = requestAnimationFrame(step); } }
    kick();
    return {
      set: function (t) { target = t; kick(); },
      get: function () { return x; },
      stop: function () { live = false; cancelAnimationFrame(raf); }
    };
  }

  /* Arrastre con pointer events + setPointerCapture. Devuelve {mover}. */
  function drag(handle, node, opts) {
    opts = opts || {};
    var origin = null;
    handle.style.touchAction = "none";
    if (!opts.keepCursor) handle.style.cursor = "grab";
    handle.addEventListener("pointerdown", function (ev) {
      if (ev.button !== 0) return;
      if (ev.target.closest("button,input,textarea,a,select,[data-no-drag]")) return;
      origin = { x: ev.clientX, y: ev.clientY, left: node.offsetLeft, top: node.offsetTop };
      try { handle.setPointerCapture(ev.pointerId); } catch (e) {}
      if (!opts.keepCursor) handle.style.cursor = "grabbing";
      node.classList.add("is-dragging");
      if (opts.onStart) opts.onStart();
      ev.preventDefault();
    });
    handle.addEventListener("pointermove", function (ev) {
      if (!origin) return;
      var x = origin.left + (ev.clientX - origin.x);
      var y = origin.top + (ev.clientY - origin.y);
      if (opts.clamp) { var n = opts.clamp(x, y); x = n.x; y = n.y; }
      node.style.left = x + "px"; node.style.top = y + "px";
      if (opts.onMove) opts.onMove(x, y);
    });
    function release(ev) {
      if (!origin) return;
      origin = null;
      if (!opts.keepCursor) handle.style.cursor = "grab";
      node.classList.remove("is-dragging");
      if (opts.onEnd) opts.onEnd(ev);
    }
    handle.addEventListener("pointerup", release);
    handle.addEventListener("pointercancel", release);
  }

  function toast(msg) {
    var box = document.querySelector(".toasts");
    if (!box) {
      box = document.createElement("div");
      box.className = "toasts";
      box.setAttribute("aria-live", "polite");
      document.body.appendChild(box);
    }
    var t = document.createElement("div");
    t.className = "toast"; t.textContent = msg;
    box.appendChild(t);
    setTimeout(function () {
      t.classList.add("out");
      setTimeout(function () { t.remove(); }, 200);
    }, 2600);
  }

  function ripple(parent, x, y, color) {
    var r = document.createElement("div");
    r.className = "ripple";
    r.style.left = x + "px"; r.style.top = y + "px";
    if (color) r.style.borderColor = color;
    parent.appendChild(r);
    setTimeout(function () { r.remove(); }, reducedMotion ? 60 : 620);
  }

  /* Onda de "toque" + punto, para el celular. */
  function tapWave(parent, x, y) {
    ripple(parent, x, y);
    var p = document.createElement("div");
    p.style.cssText = "position:absolute;width:10px;height:10px;margin:-5px 0 0 -5px;border-radius:50%;background:var(--primary);left:" +
      x + "px;top:" + y + "px;pointer-events:none;transition:opacity 300ms ease-out,transform 300ms ease-out";
    parent.appendChild(p);
    requestAnimationFrame(function () {
      p.style.transform = "scale(0.4)"; p.style.opacity = "0";
    });
    setTimeout(function () { p.remove(); }, 360);
  }

  /* Iconos SVG inline coherentes (trazo 1.75, round). */
  var I = {
    back: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 5l-7 7 7 7"/></svg>',
    pc: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M9 20h6M12 16v4"/></svg>',
    phone: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" aria-hidden="true"><rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/></svg>',
    tablet: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" aria-hidden="true"><rect x="4" y="2.5" width="16" height="19" rx="3"/><path d="M11 18.5h2"/></svg>',
    mac: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2.5" y="4" width="19" height="13" rx="2"/><path d="M8 21h8"/></svg>',
    bolt: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M13 2L4.5 13.5H11L10 22l8.5-11.5H12L13 2z"/></svg>',
    clip: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5" y="4" width="14" height="17" rx="2"/><path d="M9 4a2 2 0 0 1 6 0"/></svg>',
    file: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 2.5h8l4 4V21.5H6z"/><path d="M14 2.5v4h4"/></svg>',
    cloud: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M7 18a4.5 4.5 0 0 1-.4-9A6 6 0 0 1 18.3 10 3.8 3.8 0 0 1 17.5 18H7z"/></svg>',
    cursor: '<svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M6 3l14 7-6.5 1.5L10 18 6 3z"/></svg>',
    kb: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" aria-hidden="true"><rect x="2.5" y="6" width="19" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M6 14h.01M18 14h.01M9 14h6"/></svg>',
    check: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 12.5l5 5L20 6.5"/></svg>',
    warn: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" aria-hidden="true"><path d="M12 3.5L22 20H2z"/><path d="M12 10v4.5M12 17.5h.01"/></svg>',
    sync: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 11a8 8 0 0 0-14.9-3M4 5v4h4M4 13a8 8 0 0 0 14.9 3M20 19v-4h-4"/></svg>'
  };

  function icon(name) { return I[name] || ""; }

  global.Compartir = {
    theme: theme, spring: spring, drag: drag, toast: toast,
    ripple: ripple, tapWave: tapWave, icon: icon,
    reducedMotion: reducedMotion
  };
})(window);
