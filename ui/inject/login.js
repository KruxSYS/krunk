// Login forms: tell the browser a login form exists (key icon), report a
// submitted login so it can offer "Save password?", fill a login the user
// picked in the browser's own (trusted) prompt, and report when a login
// field gets or loses the focus so the browser can show its suggestions.
// Announcing and saving happen in the top-level document only; the focus
// messages come from every http(s) frame (the browser matches the frame's
// own origin), so a login form inside an iframe gets suggestions too.
//
// 0.37.0: fields inside open shadow roots (web components, e.g. Reddit's) count as well, and
// forms without a <form> element; addresses, names, phone numbers and e-mail addresses are
// recognised for the vault's address autofill.
(function () {
  'use strict';
  if (typeof __lbHost !== 'object' || !__lbHost) return;
  if (location.protocol !== 'https:' && location.protocol !== 'http:') return;
  // Never on Krunk's own pages (they are not web content).
  if (/(^|\.)krunk\.invalid$/.test(location.hostname)) return;
  var host = __lbHost;
  var isTop = window.top === window;
  var announced = false;
  var lastSubmit = { value: null, time: 0 };
  var focused = null; // the login field that has the focus (suggestions fill its form)
  var quietUntil = 0;  // no focus report right after a fill (the filled field gets the focus)

  // ---- open shadow roots (0.37.0) ----
  // The open shadow roots of custom elements seen so far, in the order their hosts were found.
  // They are looked for only when a form is looked for (a page without web components costs
  // one cheap pass), and an event from inside one adds it too.
  var roots = [];
  var rootSet = typeof WeakSet === 'function' ? new WeakSet() : null;
  function addRoot(r) {
    if (!r || !rootSet || rootSet.has(r)) return false;
    rootSet.add(r);
    roots.push(r);
    if (observer) observer.observe(r, { childList: true, subtree: true });
    return true;
  }
  // A whole-document pass at most once a second (a page without forms changes often).
  var scannedAt = 0;
  function scanRoots(root, force) {
    if (!root) {
      var now = Date.now();
      if (!force && now - scannedAt < 1000) return false;
      scannedAt = now;
    }
    var all = root ? root.querySelectorAll('*') : document.getElementsByTagName('*');
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      if (el.localName.indexOf('-') !== -1 && el.shadowRoot) {
        if (addRoot(el.shadowRoot)) scanRoots(el.shadowRoot);
      }
    }
  }
  function liveRoots() {
    roots = roots.filter(function (r) { return r.host && r.host.isConnected; });
    return roots;
  }
  // The element an event really happened on (inside a shadow root: the host is the target).
  function origin(e) {
    var p = e.composedPath ? e.composedPath() : null;
    var t = p && p.length ? p[0] : e.target;
    if (t && t !== e.target && t.getRootNode) {
      // Remember the shadow roots on the way up.
      for (var n = t.getRootNode(); n && n.host; n = n.host.getRootNode()) addRoot(n);
    }
    return t;
  }
  // Is `node` inside `scope`, across shadow boundaries?
  function within(scope, node) {
    if (!scope || scope === document) return true;
    for (var n = node; n; ) {
      if (n === scope) return true;
      n = n.parentNode || (n.host || null);
    }
    return false;
  }
  // Every element matching `sel` in `scope` (default: the document), shadow roots included.
  // With shadow results the list is in screen order (top, then left), which is the order that
  // matters for "the text field before the password".
  function deepAll(scope, sel) {
    var root = scope || document;
    var out = Array.prototype.slice.call(root.querySelectorAll(sel));
    var live = liveRoots();
    if (!live.length) return out;
    var extra = false;
    live.forEach(function (r) {
      if (r === root || !within(root, r.host)) return;
      var found = r.querySelectorAll(sel);
      for (var i = 0; i < found.length; i++) { out.push(found[i]); extra = true; }
    });
    if (extra) {
      out = out.filter(function (el, i) { return out.indexOf(el) === i; });
      out.sort(function (a, b) {
        var ra = a.getBoundingClientRect(), rb = b.getBoundingClientRect();
        return Math.abs(ra.top - rb.top) > 4 ? ra.top - rb.top : ra.left - rb.left;
      });
    }
    return out;
  }
  // The form a field belongs to: its <form>, else the closest form or dialog around it (across
  // shadow boundaries), else the document.
  function scopeOf(el) {
    if (!el) return document;
    if (el.form) return el.form;
    for (var n = el; n; ) {
      var f = n.closest && n.closest('form, dialog, [role="dialog"]');
      if (f) return f;
      var r = n.getRootNode && n.getRootNode();
      n = r && r.host ? r.host : null;
    }
    return document;
  }
  function closestDeep(el, sel) {
    for (var n = el; n; ) {
      var f = n.closest && n.closest(sel);
      if (f) return f;
      var r = n.getRootNode && n.getRootNode();
      n = r && r.host ? r.host : null;
    }
    return null;
  }

  function visible(el) {
    return !!(el && !el.disabled && (el.offsetWidth || el.offsetHeight || el.getClientRects().length));
  }
  function passwordFields(scope) {
    return deepAll(scope, 'input[type="password"]').filter(visible);
  }
  function textType(el) {
    var type = (el.getAttribute('type') || 'text').toLowerCase();
    return type === 'text' || type === 'email' || type === 'tel';
  }
  // The username is the closest visible text-like input before the password.
  function usernameFor(pw) {
    var inputs = deepAll(scopeOf(pw), 'input');
    var found = null;
    for (var i = 0; i < inputs.length; i++) {
      var el = inputs[i];
      if (el === pw) break;
      if (textType(el) && visible(el)) found = el;
    }
    return found;
  }
  // A username or email field on a login's first step (0.11.2): no password field in its form
  // (the password comes on the next step), and it says it is one.
  var ID_RE = /(user|e-?mail|login|identifier|account|signin)/i;
  function identifierField(el) {
    if (!el || el.tagName !== 'INPUT' || !visible(el) || !textType(el)) return false;
    var scope = scopeOf(el);
    if (passwordFields(scope).length) return false;
    var ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    if (/\b(username|webauthn)\b/.test(ac)) return true;
    if (ac && ac !== 'on' && ac !== 'off' && !/\bemail\b/.test(ac)) return false;
    var hint = (el.name || '') + ' ' + (el.id || '') + ' ' + (el.getAttribute('placeholder') || '') + ' ' + (el.getAttribute('aria-label') || '');
    return ID_RE.test(hint) && (scope !== document ? deepAll(scope, 'input[type="text"], input[type="email"], input[type="tel"], input:not([type])').length <= 2 : true);
  }
  // The username of a password step whose page shows none: a hidden username field the site
  // keeps for password managers.
  function hiddenUsername(scope) {
    var el = deepAll(scope, 'input[autocomplete~="username"]')[0] || deepAll(null, 'input[autocomplete~="username"]')[0];
    return el && el.value ? el : null;
  }
  // The password field a username field belongs to (the first one after it in its form).
  function passwordFor(user) {
    var pws = passwordFields(scopeOf(user));
    for (var i = 0; i < pws.length; i++) if (usernameFor(pws[i]) === user) return pws[i];
    return null;
  }

  var recheck = null;
  function check() {
    if (announced) return;
    // (A pass skipped for the once-a-second limit is made up for while the page is watched.)
    if (!passwordFields().length && scanRoots() === false && !recheck && observer) {
      recheck = setTimeout(function () { recheck = null; check(); }, Math.max(50, scannedAt + 1000 - Date.now()));
    }
    if (passwordFields().length) {
      announced = true;
      host.postMessage({ lb: 'loginForm' });
    }
  }

  function capture(scope) {
    var pw = passwordFields(scope && scope.querySelectorAll ? scope : null)[0] || passwordFields()[0];
    if (!pw || !pw.value) return;
    var now = Date.now();
    if (lastSubmit.value === pw.value && now - lastSubmit.time < 3000) return;
    lastSubmit = { value: pw.value, time: now };
    var user = usernameFor(pw) || hiddenUsername(scopeOf(pw));
    host.postMessage({
      lb: 'submit',
      username: user ? String(user.value).slice(0, 512) : '',
      password: String(pw.value).slice(0, 1024),
    });
  }

  // A checkout: a form with a card number is sent (0.6.0). Expiry and name go along when the
  // form has them; the security code never leaves the page.
  var lastCard = { value: null, time: 0 };
  function captureCard(scope) {
    var fields = cardFields(scope && scope.querySelectorAll ? scope : null);
    var num = null;
    for (var i = 0; i < fields.length; i++) if (cardField(fields[i]) === 'cc-number') { num = fields[i]; break; }
    if (!num || !num.value) return;
    var digits = num.value.replace(/[\s-]/g, '');
    if (!/^\d{12,19}$/.test(digits)) return;
    var now = Date.now();
    if (lastCard.value === digits && now - lastCard.time < 3000) return;
    lastCard = { value: digits, time: now };
    var m = { lb: 'cardSubmit', number: digits, expMonth: 0, expYear: 0, name: '' };
    fields.forEach(function (f) {
      var k = cardField(f), v = String(f.value || '').trim();
      if (k === 'cc-name') m.name = v.slice(0, 128);
      else if (k === 'cc-exp-month') m.expMonth = parseInt(v, 10) || 0;
      else if (k === 'cc-exp-year') m.expYear = v.length === 2 ? 2000 + parseInt(v, 10) : parseInt(v, 10) || 0;
      else if (k === 'cc-exp') { var p = v.match(/^(\d{1,2})\s*[\/\-\s]\s*(\d{2,4})$/); if (p) { m.expMonth = parseInt(p[1], 10); m.expYear = p[2].length === 2 ? 2000 + parseInt(p[2], 10) : parseInt(p[2], 10); } }
    });
    host.postMessage(m);
  }

  // A login's first step was sent (0.11.2): its username goes to the browser, which uses it
  // when the password step has no username field.
  var lastIdentifier = null;
  function captureIdentifier(scope) {
    var fields = deepAll(scope && scope.querySelectorAll ? scope : null, 'input').filter(identifierField);
    var f = fields[0];
    var v = f ? String(f.value || '').trim() : '';
    if (!v || v === lastIdentifier) return;
    lastIdentifier = v;
    host.postMessage({ lb: 'identifier', username: v.slice(0, 256) });
  }

  // ---- addresses (0.37.0): names, postal addresses, phone numbers, e-mail addresses ----
  // The autocomplete tokens first (the last field token of the attribute: "shipping
  // address-line1", "section-x tel"), then the name, id, label and placeholder (English and
  // German).
  var ADDR_TOKENS = {
    'name': 'name', 'given-name': 'givenName', 'additional-name': 'additionalName', 'family-name': 'familyName',
    'organization': 'organization', 'street-address': 'street', 'address-line1': 'line1', 'address-line2': 'line2',
    'address-line3': 'line3', 'address-level2': 'city', 'address-level1': 'region', 'postal-code': 'postalCode',
    'country': 'country', 'country-name': 'countryName', 'tel': 'phone', 'tel-national': 'phone', 'email': 'email',
  };
  var ADDR_HINTS = [
    ['email', /e-?mail/i],
    ['phone', /phone|\btel\b|telefon|mobil|handy|\bcell/i],
    ['givenName', /first.?name|given.?name|\bfname\b|fore.?name|vorname/i],
    ['familyName', /last.?name|family.?name|surname|\blname\b|nach.?name|familien.?name/i],
    ['additionalName', /middle.?name|additional.?name|second.?name/i],
    ['organization', /company|organi[sz]ation|firma|unternehmen|business.?name/i],
    ['line2', /address.?(line)?.?2|addr.?2|adress.?zusatz|zusatz|apartment|suite/i],
    ['line3', /address.?(line)?.?3|addr.?3/i],
    ['postalCode', /\bzip|postal|post.?code|\bplz\b|postleitzahl/i],
    ['city', /city|town|\bort\b|stadt|wohnort|locality/i],
    ['region', /\bstate\b|province|region|county|bundesland/i],
    ['country', /country|\bland\b|staat/i],
    ['line1', /street|address.?(line)?.?1|addr.?1|stra(ss|ß)e|anschrift|^\s*(address|adresse)\b/i],
    ['name', /full.?name|your.?name|^\s*name\b|\bname\s*$|ihr.?name|vollst(ä|ae)ndiger.?name/i],
  ];
  function labelText(el) {
    var t = '';
    if (el.labels && el.labels.length) t = el.labels[0].textContent || '';
    else if (el.id) {
      var r = el.getRootNode ? el.getRootNode() : document;
      var l = r.querySelector && r.querySelector('label[for="' + (window.CSS && CSS.escape ? CSS.escape(el.id) : el.id) + '"]');
      if (l) t = l.textContent || '';
    }
    return t.replace(/\s+/g, ' ').trim().slice(0, 80);
  }
  function addressField(el) {
    if (!el || !visible(el)) return null;
    var tag = el.tagName;
    if (tag === 'INPUT') {
      var type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type !== 'text' && type !== 'email' && type !== 'tel' && type !== 'search' && type !== '') return null;
      if (type === 'search') return null;
    } else if (tag !== 'SELECT' && tag !== 'TEXTAREA') return null;
    if (tag === 'INPUT' && cardField(el)) return null;
    var ac = (el.getAttribute('autocomplete') || '').toLowerCase().trim();
    if (ac) {
      var tokens = ac.split(/\s+/);
      for (var i = tokens.length - 1; i >= 0; i--) {
        if (tokens[i].indexOf('cc-') === 0) return null;
        if (/^(username|current-password|new-password|one-time-code)$/.test(tokens[i])) return null;
        if (ADDR_TOKENS[tokens[i]]) return { kind: ADDR_TOKENS[tokens[i]], token: true };
      }
      if (ac !== 'on' && ac !== 'off' && !/^section-/.test(tokens[0])) return null;
    }
    var hint = [el.name || '', el.id || '', el.getAttribute('placeholder') || '', el.getAttribute('aria-label') || '', labelText(el)].join(' | ');
    if (/user.?name|benutzer|login|passw|search|suche|coupon|gutschein|captcha/i.test(hint)) return null;
    for (var j = 0; j < ADDR_HINTS.length; j++) {
      // A hint is matched against each part on its own (`^name` must not match "name | Your city").
      var parts = hint.split(' | ');
      for (var k = 0; k < parts.length; k++) if (parts[k] && ADDR_HINTS[j][1].test(parts[k])) return { kind: ADDR_HINTS[j][0], token: false };
    }
    if (tag === 'INPUT') {
      var t2 = (el.getAttribute('type') || '').toLowerCase();
      if (t2 === 'email') return { kind: 'email', token: false };
      if (t2 === 'tel') return { kind: 'phone', token: false };
    }
    return null;
  }
  // The address fields of a form: none in a login form (a password field), and a form needs
  // two of them unless its fields say what they are by their autocomplete tokens.
  function addressFields(scope) {
    if (passwordFields(scope).length) return [];
    var out = [];
    deepAll(scope, 'input, select, textarea').forEach(function (el) {
      var k = addressField(el);
      if (k) out.push({ el: el, kind: k.kind, token: k.token });
    });
    if (out.length < 2 && !(out.length === 1 && out[0].token && out[0].kind !== 'email' && out[0].kind !== 'phone')) return [];
    return out;
  }
  function addressKind(el) {
    var k = addressField(el);
    if (!k) return null;
    var list = addressFields(scopeOf(el));
    for (var i = 0; i < list.length; i++) if (list[i].el === el) return k;
    return null;
  }
  function selectedText(el) {
    var o = el.options && el.options[el.selectedIndex];
    return o ? String(o.textContent || '').trim() : '';
  }
  var lastAddress = { key: null, time: 0 };
  function captureAddress(scope) {
    var list = addressFields(scope && scope.querySelectorAll ? scope : null);
    if (!list.length) return;
    var f = {}, lines = [];
    var cap = function (v, n) { return String(v || '').trim().slice(0, n); };
    list.forEach(function (x) {
      var v = x.el.tagName === 'SELECT' ? x.el.value : x.el.value;
      if (!v || !String(v).trim()) return;
      switch (x.kind) {
        case 'line1': lines[0] = cap(v, 300); break;
        case 'line2': lines[1] = cap(v, 300); break;
        case 'line3': lines[2] = cap(v, 300); break;
        case 'street': f.street = cap(v, 1000); break;
        case 'country':
          if (x.el.tagName === 'SELECT') {
            var code = String(v).trim();
            if (/^[a-z]{2}$/i.test(code)) f.country = code.toUpperCase();
            f.countryName = cap(selectedText(x.el), 100);
          } else if (/^[a-z]{2}$/i.test(String(v).trim())) f.country = String(v).trim().toUpperCase();
          else f.countryName = cap(v, 100);
          break;
        case 'region': f.region = cap(x.el.tagName === 'SELECT' ? (selectedText(x.el) || v) : v, 200); break;
        case 'email': f.email = cap(v, 254); break;
        case 'phone': f.phone = cap(v, 64); break;
        case 'postalCode': f.postalCode = cap(v, 64); break;
        default: f[x.kind] = cap(v, 200);
      }
    });
    if (!f.street && lines.length) f.street = lines.filter(Boolean).join('\n');
    if (f.name && !f.givenName && !f.familyName) {
      var parts = f.name.split(/\s+/);
      if (parts.length > 1) { f.familyName = parts.pop(); f.givenName = parts.join(' '); } else f.givenName = f.name;
    }
    delete f.name;
    var named = f.givenName || f.familyName || f.organization;
    if (!named || !((f.street && (f.city || f.postalCode)) || f.postalCode || f.phone || f.email)) return;
    var key = JSON.stringify(f), now = Date.now();
    if (lastAddress.key === key && now - lastAddress.time < 3000) return;
    lastAddress = { key: key, time: now };
    host.postMessage({ lb: 'addressSubmit', fields: f });
  }
  // `v` compared loosely: case, accents and punctuation do not count.
  function loose(v) {
    return String(v || '').toLowerCase().normalize('NFD').replace(/[̀-ͯ]/g, '').replace(/ß/g, 's').replace(/[^a-z0-9]/g, '');
  }
  function chooseOption(sel, wanted) {
    var opts = sel.options || [];
    for (var w = 0; w < wanted.length; w++) {
      var want = loose(wanted[w]);
      if (!want) continue;
      for (var i = 0; i < opts.length; i++) {
        if (loose(opts[i].value) === want || loose(opts[i].textContent) === want) return opts[i].value;
      }
    }
    // A name that starts the option's text ("Bavaria" for "Bavaria (BY)").
    for (var w2 = 0; w2 < wanted.length; w2++) {
      var want2 = loose(wanted[w2]);
      if (want2.length < 4) continue;
      for (var j = 0; j < opts.length; j++) if (loose(opts[j].textContent).indexOf(want2) === 0) return opts[j].value;
    }
    return null;
  }
  // The address field the dropdown was opened for: a press on the dropdown blurs the page's field
  // (so `focused` is gone by the time the fill arrives), and the fill must stay in its form.
  var addressAnchor = null;
  function fillAddress(a) {
    var anchor = focused || (addressAnchor && addressAnchor.isConnected ? addressAnchor : null);
    var first = anchor ? null : addressFields(null)[0];
    var scope = anchor ? scopeOf(anchor) : first ? scopeOf(first.el) : document;
    var list = addressFields(scope === document ? null : scope);
    if (!list.length) return;
    var lines = String(a.street || '').split('\n');
    var full = [a.givenName, a.additionalName, a.familyName].filter(Boolean).join(' ');
    var hasLine2 = list.some(function (x) { return x.kind === 'line2'; });
    var hasLine3 = list.some(function (x) { return x.kind === 'line3'; });
    list.forEach(function (x) {
      var el = x.el, v = null;
      switch (x.kind) {
        case 'name': v = full; break;
        case 'street': v = el.tagName === 'TEXTAREA' ? lines.join('\n') : lines.join(', '); break;
        case 'line1': v = hasLine2 ? lines[0] : lines.join(', '); break;
        case 'line2': v = hasLine3 ? (lines[1] || '') : lines.slice(1).join(', '); break;
        case 'line3': v = lines.slice(2).join(', '); break;
        case 'country': v = el.tagName === 'SELECT' ? chooseOption(el, [a.country, a.countryName]) : (a.countryName || a.country); break;
        case 'countryName': v = el.tagName === 'SELECT' ? chooseOption(el, [a.countryName, a.country]) : a.countryName; break;
        case 'region': v = el.tagName === 'SELECT' ? chooseOption(el, [a.region]) : a.region; break;
        default: v = a[x.kind];
      }
      if (v === null || v === undefined || v === '') return;
      setValue(el, v);
    });
  }

  if (isTop) {
    // Form submissions, Enter in a password field, and clicks on submit-like
    // buttons (for script-driven login forms without a real submit; 0.37.0: also inside
    // shadow roots and without a <form>).
    document.addEventListener('submit', function (e) { capture(e.target); captureCard(e.target); captureIdentifier(e.target); captureAddress(e.target); }, true);
    document.addEventListener('keydown', function (e) {
      if (e.key !== 'Enter') return;
      var t = origin(e);
      if (t && t.type === 'password') capture(scopeOf(t));
      else if (identifierField(t)) captureIdentifier(scopeOf(t));
      else if (t && addressField(t)) captureAddress(scopeOf(t));
    }, true);
    document.addEventListener('click', function (e) {
      var t = origin(e);
      var b = closestDeep(t, 'button, input[type="submit"], [role="button"]');
      if (!b) return;
      var form = b.form || scopeOf(b);
      var scope = form === document ? null : form;
      if (passwordFields(scope).length) capture(scope);
      else captureIdentifier(scope);
      if (cardFields(scope).length) captureCard(scope);
      captureAddress(scope);
    }, true);
  }

  // ---- suggestions: which login field has the focus ----
  // Payment-card fields (0.6.0): the autocomplete tokens, else common names.
  var CARD_RE = /(card.?num|cardnumber|ccnum|cc-number|cc_number|credit.?card|\bpan\b)/i;
  function cardField(el) {
    if (!el || el.tagName !== 'INPUT') return null;
    var ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    if (ac.indexOf('cc-') === 0) return ac;
    var hint = (el.name || '') + ' ' + (el.id || '') + ' ' + (el.getAttribute('placeholder') || '');
    return CARD_RE.test(hint) ? 'cc-number' : null;
  }
  function cardFields(scope) {
    return deepAll(scope, 'input').filter(function (el) { return visible(el) && cardField(el); });
  }
  function fieldKind(el) {
    if (!el || !visible(el)) return null;
    if (el.tagName !== 'INPUT') return addressKind(el) ? 'address' : null;
    var cc = cardField(el);
    if (cc) return cc === 'cc-csc' ? null : 'card';
    var type = (el.getAttribute('type') || 'text').toLowerCase();
    if (type === 'password') {
      // A new password is being chosen (0.6.0): the browser offers a generated one. The
      // browser re-checks with its own heuristics from the details sent along.
      var ac = (el.getAttribute('autocomplete') || '').toLowerCase();
      return ac === 'new-password' || passwordFields(scopeOf(el)).length >= 2 ? 'newPassword' : 'password';
    }
    if (textType(el) && (passwordFor(el) || identifierField(el))) return 'username';
    return addressKind(el) ? 'address' : null;
  }
  // What the browser needs to decide whether this is a sign-up or change-password form.
  function formDetails(el) {
    var scope = scopeOf(el);
    var root = scope === document ? document.body || document.documentElement : scope;
    var text = ((root && root.textContent) || '') + ' ' + deepAll(scope, 'button, input[type="submit"]').map(function (b) { return b.value || b.textContent || ''; }).join(' ');
    var d = {
      autocomplete: (el.getAttribute('autocomplete') || '').slice(0, 32),
      passwords: passwordFields(scope).length,
      formText: text.replace(/\s+/g, ' ').trim().slice(0, 300),
    };
    // 0.35.0: the field's own password rules (Apple's `passwordrules` attribute) and length
    // limits, so a generated password fits the site.
    if ((el.type || '').toLowerCase() === 'password') {
      var rules = el.getAttribute('passwordrules');
      if (rules) d.passwordRules = rules.slice(0, 512);
      if (el.maxLength > 0) d.maxLength = el.maxLength;
      if (el.minLength > 0) d.minLength = el.minLength;
    }
    return d;
  }
  function report(el, kind) {
    var r = el.getBoundingClientRect();
    var m = { lb: 'fieldFocus', field: kind, rect: { x: r.left, y: r.top, width: r.width, height: r.height } };
    if (kind === 'address') {
      m.autocomplete = addressKind(el).kind.slice(0, 32);
    } else if (kind !== 'username') {
      var d = formDetails(el);
      m.autocomplete = d.autocomplete; m.passwords = d.passwords; m.formText = d.formText;
      if (d.passwordRules) m.passwordRules = d.passwordRules;
      if (d.maxLength) m.maxLength = d.maxLength;
      if (d.minLength) m.minLength = d.minLength;
    }
    host.postMessage(m);
  }
  function blur() {
    if (!focused) return;
    focused = null;
    host.postMessage({ lb: 'fieldBlur' });
  }
  document.addEventListener('focusin', function (e) {
    var t = origin(e);
    // A field inside a shadow root: its form's other fields may be in other roots.
    if (t && t !== e.target) scanRoots();
    var kind = fieldKind(t);
    if (!kind) { blur(); return; }
    focused = t;
    if (kind === 'address') addressAnchor = t;
    if (Date.now() < quietUntil) return;
    report(t, kind);
  }, true);
  document.addEventListener('focusout', function (e) {
    if (origin(e) === focused) blur();
  }, true);
  // Typing or Esc dismisses the suggestions; they come back on the next focus.
  document.addEventListener('input', function (e) { if (focused && origin(e) === focused) blur(); }, true);
  document.addEventListener('keydown', function (e) { if (e.key === 'Escape' && focused) blur(); }, true);
  window.addEventListener('scroll', function () { if (focused) blur(); }, true);

  // The value set the way typing sets it (the element's own prototype setter, so frameworks
  // that track the value see a change), then `input` and `change` that also leave a shadow root.
  function setValue(el, value) {
    var proto = el.tagName === 'SELECT' ? HTMLSelectElement.prototype : el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    var setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
    setter.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  }

  // Fill only on the browser's message (sent after the user chose a login). The form of
  // the field that had the focus is filled; otherwise the first login form.
  host.addEventListener('message', function (e) {
    var d = e.data;
    if (!d || !d.lbFill) return;
    if (d.lbFill.address) {
      fillAddress(d.lbFill.address);
      focused = null;
      quietUntil = Date.now() + 1000;
      return;
    }
    if (d.lbFill.card) {
      // A saved card: every card field of the form that has the focus (or the first form
      // with one), by its autocomplete token or name; the security code is never filled.
      var c = d.lbFill.card;
      var first = cardFields()[0];
      var scope = (focused && scopeOf(focused)) || (first && scopeOf(first)) || document;
      var mm = String(c.expMonth).padStart(2, '0'), yy = String(c.expYear);
      cardFields(scope === document ? null : scope).forEach(function (f) {
        var k = cardField(f);
        var hint = ((f.name || '') + ' ' + (f.id || '')).toLowerCase();
        if (k === 'cc-number') setValue(f, c.number);
        else if (k === 'cc-name' || k === 'cc-given-name' || k === 'cc-family-name') setValue(f, c.name);
        else if (k === 'cc-exp-month') setValue(f, mm);
        else if (k === 'cc-exp-year') setValue(f, /2-digit|yy$/.test(hint) || f.maxLength === 2 ? yy.slice(2) : yy);
        else if (k === 'cc-exp') setValue(f, mm + '/' + yy.slice(2));
      });
      focused = null;
      quietUntil = Date.now() + 1000;
      return;
    }
    scanRoots(null, true);
    var pw = null, user = null;
    var target = focused || document.activeElement;
    // (The page's active element is a shadow host when the field is inside one.)
    while (target && target.shadowRoot && target.shadowRoot.activeElement) target = target.shadowRoot.activeElement;
    var kind = fieldKind(target);
    if (kind === 'password' || kind === 'newPassword') { pw = target; user = usernameFor(pw); }
    else if (kind === 'username') { user = target; pw = passwordFor(user); }
    if (!pw && user && kind === 'username') {
      // A login's first step: only the username (the password comes on the next step).
      if (d.lbFill.username) setValue(user, d.lbFill.username);
      focused = null;
      quietUntil = Date.now() + 1000;
      user.focus();
      return;
    }
    if (!pw) { scanRoots(); pw = passwordFields()[0]; user = pw ? usernameFor(pw) || hiddenUsername(scopeOf(pw)) : null; }
    if (!pw) return;
    if (d.lbFill.generated) {
      // A generated password: every password field of the form (the confirm field too),
      // the username is left alone.
      passwordFields(scopeOf(pw)).forEach(function (f) { setValue(f, d.lbFill.password); });
      focused = null;
      quietUntil = Date.now() + 1000;
      pw.focus();
      return;
    }
    if (user && d.lbFill.username) setValue(user, d.lbFill.username);
    setValue(pw, d.lbFill.password);
    focused = null;
    quietUntil = Date.now() + 1000;
    pw.focus();
  });

  if (!isTop) return;
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', check, { once: true });
  else check();
  // Late login forms (rendered by script, or shown after a click): the DOM is watched only for
  // a while, from the start until 10 s after the page loaded and for 5 s after a click or a
  // history change (0.7.0, R24; up to 0.6.0 the whole document was watched for as long as no
  // password field appeared, which cost every busy page time). Observe `document`, not
  // documentElement: this runs at document creation, when documentElement may not exist yet.
  // 0.37.0: the shadow roots found so far are watched too (a dialog rendered inside one).
  var timer = null, until = Infinity, observer = null;
  function watch(ms) {
    if (announced) return;
    until = Math.max(until === Infinity ? 0 : until, Date.now() + ms);
    if (!observer) {
      observer = new MutationObserver(function () {
        if (announced || Date.now() > until) { observer.disconnect(); observer = null; return; }
        clearTimeout(timer);
        timer = setTimeout(check, 400);
      });
      observer.observe(document, { childList: true, subtree: true });
      liveRoots().forEach(function (r) { observer.observe(r, { childList: true, subtree: true }); });
    }
  }
  watch(Infinity);
  window.addEventListener('load', function () { until = Date.now() + 10000; }, { once: true });
  document.addEventListener('click', function () { watch(5000); setTimeout(check, 400); }, true);
  window.addEventListener('popstate', function () { watch(5000); }, true);
  window.addEventListener('hashchange', function () { watch(5000); }, true);
})();
