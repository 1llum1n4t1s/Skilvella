"use strict";
(() => {
  const languageSelector = document.querySelector("[data-language-selector]");
  // 旧版のブラウザー設定は、最初のGETで同じ接続先のCookieへ引き継ぐ。
  const languageCookie = document.body.dataset.languageCookie;
  if (languageCookie) {
    try {
      const oldLanguage = localStorage.getItem("skilvella.language");
      const legacyChoices = ["auto", "ja", "en", "zh-CN", "zh-TW", "ko", "es", "fr", "de", "pt-BR"];
      const cookiePrefix = languageCookie + "=";
      const readLanguageCookie = () => document.cookie.split(";").map(cookie => cookie.trim()).find(cookie => cookie.startsWith(cookiePrefix));
      if (legacyChoices.includes(oldLanguage) && !legacyChoices.includes(readLanguageCookie()?.slice(cookiePrefix.length))) {
        document.cookie = cookiePrefix + oldLanguage + "; Max-Age=31536000; Path=/; SameSite=Lax";
        if (readLanguageCookie() === cookiePrefix + oldLanguage) {
          try { localStorage.removeItem("skilvella.language"); } catch {}
          if (oldLanguage !== "auto" && (oldLanguage !== document.documentElement.lang || languageSelector)) {
            window.location.reload();
            return;
          }
        }
      }
    } catch { /* ストレージを利用できない場合も自動選択で表示する。 */ }
  }
  const messages = JSON.parse(document.body.dataset.clientMessages);
  const t = (id, values = {}) => (Object.hasOwn(messages, id) ? messages[id] : id).replace(/\{(\w+)\}/g, (token, name) =>
    Object.hasOwn(values, name) ? values[name] : token);
  languageSelector?.addEventListener("change", () => languageSelector.form.requestSubmit());
  // 設定の保存ボタンは出さない。チェック・選択は切り替えたとき、文字入力は確定したときに送る。
  document.querySelectorAll("form[data-save-on-change]").forEach(form => {
    const save = () => {
      if (form.dataset.submitting === "true") return;
      form.requestSubmit();
    };
    form.addEventListener("change", event => {
      const target = event.target;
      if (!(target instanceof HTMLInputElement || target instanceof HTMLSelectElement)) return;
      if (target.type === "hidden" || target.disabled) return;
      save();
    });
    form.addEventListener("keydown", event => {
      if (event.key !== "Enter" || event.isComposing) return;
      if (!(event.target instanceof HTMLInputElement)) return;
      if (event.target.type === "checkbox" || event.target.type === "radio") return;
      event.preventDefault();
      save();
    });
  });
  const operationKey = "skilvella-policy-operation";
  async function refreshPolicyDisplay() {
    if (document.querySelector("form[data-editor]")) {
      const form = document.querySelector('form[action$="/codex"]');
      if (form) {
        const response = await fetch(form.action.replace(/\/codex$/, ""), { cache: "no-store" });
        if (!response.ok) throw new Error("Cannot refresh policy");
        const latest = new DOMParser().parseFromString(await response.text(), "text/html").querySelector('form[action$="/codex"]');
        if (!latest) throw new Error("Cannot refresh policy");
        form.replaceWith(latest);
      }
      document.documentElement.classList.remove("policy-restoring");
      showRecoveryNotice();
    } else if (document.querySelector(".codex-policy-form") || window.location.pathname === "/" || window.location.pathname === "/settings") {
      window.location.replace(window.location.href);
    } else {
      document.documentElement.classList.remove("policy-restoring");
      showRecoveryNotice();
    }
  }
  window.addEventListener("skilvella:restore-policies", () => {
    void (async () => {
      // 復元された文書でも記録を読み直す。
      let record;
      try { record = sessionStorage.getItem(operationKey); } catch { await refreshPolicyDisplay(); return; }
      if (record) await recoverPolicyOperation();
      else await refreshPolicyDisplay();
    })().catch(() => { document.getElementById("policy-recovery-status").textContent = t("policy-unconfirmed"); });
  });
  async function recoverPolicyOperation() {
      try {
        const recovery = JSON.parse(sessionStorage.getItem(operationKey));
        if (!recovery || typeof recovery.id !== "string") throw new Error("Invalid operation");
        const deadline = Date.now() + 30000;
        let recoveryNotice = "";
        let csrf;
        if (!recovery.complete) {
          const settings = await fetch("/settings", { cache: "no-store" });
          if (!settings.ok) throw new Error("Missing token");
          csrf = new DOMParser().parseFromString(await settings.text(), "text/html").querySelector('input[name="csrf"]')?.value;
          if (!csrf) throw new Error("Missing token");
        }
        while (!recovery.complete) {
          const response = await fetch("/settings/policy-operations/" + encodeURIComponent(recovery.id), { method: "POST", body: new URLSearchParams({ csrf }), cache: "no-store" });
          if (!response.ok) throw new Error("Cannot confirm save");
          const status = await response.json();
          if (status.state === "cancelled" || status.state === "failed") { recoveryNotice = "policy-recovered"; break; }
          if (status.state === "sync_failed") { recoveryNotice = "policy-sync-failed"; break; }
          if (status.state === "complete") break;
          if (Date.now() >= deadline) throw new Error("Cannot confirm save");
          await new Promise(resolve => setTimeout(resolve, 500));
        }
        sessionStorage.removeItem(operationKey);
        if (recoveryNotice) sessionStorage.setItem("skilvella-policy-cancelled", recoveryNotice);
        await refreshPolicyDisplay();
      } catch {
        document.getElementById("policy-recovery-status").textContent = t("policy-unconfirmed");
      }
  }
  if (document.documentElement.classList.contains("policy-restoring")) void recoverPolicyOperation();
  function showRecoveryNotice() {
  try {
    if (sessionStorage.getItem("skilvella-policy-cancelled")) {
      const message = sessionStorage.getItem("skilvella-policy-cancelled");
      sessionStorage.removeItem("skilvella-policy-cancelled");
      const notice = document.createElement("div");
      notice.className = "notice warning";
      notice.setAttribute("role", "alert");
      notice.textContent = t(message);
      document.querySelector("main").prepend(notice);
    }
  } catch { /* ストレージを利用できない場合、保存操作側で停止する。 */ }
  }
  showRecoveryNotice();
  document.querySelectorAll("[data-mcp-address]").forEach(element => {
    element.textContent = `${window.location.origin}/mcp`;
  });
  const editor = document.querySelector("form[data-editor]");
  let dirty = editor?.dataset.dirty === "true";
  let saving = false;
  editor?.addEventListener("input", () => {
    dirty = true;
    const status = document.getElementById("edit-state");
    if (status) status.textContent = t("dirty");
  });
  window.addEventListener("beforeunload", event => {
    if (dirty && !saving) { event.preventDefault(); event.returnValue = ""; }
  });
  const confirmationDialog = document.createElement("dialog");
  confirmationDialog.className = "confirmation-dialog";
  confirmationDialog.setAttribute("aria-labelledby", "confirmation-title");
  confirmationDialog.setAttribute("aria-describedby", "confirmation-message");
  const confirmationTitle = document.createElement("h2");
  confirmationTitle.id = "confirmation-title";
  confirmationTitle.textContent = t("confirm-title");
  const confirmationMessage = document.createElement("p");
  confirmationMessage.id = "confirmation-message";
  const confirmationActions = document.createElement("div");
  confirmationActions.className = "confirmation-actions";
  const cancelButton = document.createElement("button");
  cancelButton.type = "button";
  cancelButton.textContent = t("cancel");
  cancelButton.autofocus = true;
  const confirmButton = document.createElement("button");
  confirmButton.type = "button";
  confirmButton.className = "primary";
  confirmButton.textContent = t("continue");
  confirmationActions.append(cancelButton, confirmButton);
  confirmationDialog.append(confirmationTitle, confirmationMessage, confirmationActions);
  document.body.append(confirmationDialog);
  cancelButton.addEventListener("click", () => confirmationDialog.close("cancel"));
  confirmButton.addEventListener("click", () => confirmationDialog.close("confirm"));
  confirmationDialog.addEventListener("cancel", event => {
    event.preventDefault();
    confirmationDialog.close("cancel");
  });
  function askConfirmation(message) {
    const previousFocus = document.activeElement;
    confirmationMessage.textContent = message;
    confirmationDialog.returnValue = "";
    return new Promise(resolve => {
      confirmationDialog.addEventListener("close", () => {
        if (previousFocus instanceof HTMLElement && previousFocus.isConnected) previousFocus.focus();
        resolve(confirmationDialog.returnValue === "confirm");
      }, { once: true });
      confirmationDialog.showModal();
    });
  }
  const approvedSubmissions = new WeakMap();
  let pendingConfirmation = null;
  async function confirmSubmission(form, button, message) {
    pendingConfirmation = form;
    try {
      if (!await askConfirmation(message) || !form.isConnected) return;
      if (button && (!button.isConnected || button.form !== form || button.disabled)) return;
      approvedSubmissions.set(form, { button });
      // requestSubmitで検証を再実行し、元の送信ボタンのname/valueも維持する。
      if (button) form.requestSubmit(button);
      else form.requestSubmit();
    } finally {
      approvedSubmissions.delete(form);
      pendingConfirmation = null;
    }
  }
  document.addEventListener("click", event => {
    if (!dirty || saving || event.defaultPrevented || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!link || link.hasAttribute("download") || (link.target && link.target !== "_self")) return;
    const destination = new URL(link.href, window.location.href);
    if (destination.origin !== window.location.origin) return;
    if (destination.pathname === window.location.pathname && destination.search === window.location.search && destination.hash !== window.location.hash) return;
    event.preventDefault();
    if (pendingConfirmation) return;
    pendingConfirmation = link;
    void (async () => {
      try {
        if (await askConfirmation(t("discard-navigation"))) {
          saving = true;
          window.location.assign(destination.href);
        }
      } finally {
        pendingConfirmation = null;
      }
    })();
  });
  document.addEventListener("submit", event => {
    const form = event.target;
    if (!(form instanceof HTMLFormElement)) return;
    const button = event.submitter;
    if (button?.hasAttribute("data-preview")) return;
    if (form.dataset.submitting === "true") { event.preventDefault(); return; }
    const approval = approvedSubmissions.get(form);
    approvedSubmissions.delete(form);
    const approved = approval && approval.button === button;
    if (!approved) {
      if (pendingConfirmation) { event.preventDefault(); return; }
      const messages = [];
      if (dirty && form !== editor) messages.push(t("discard-operation"));
      const confirmation = button?.dataset.confirm || form.dataset.confirm;
      if (confirmation) messages.push(confirmation + (form.dataset.confirmCount ? `\n${t("eligible")} ${form.dataset.confirmCount}` : ""));
      if (messages.length) {
        event.preventDefault();
        void confirmSubmission(form, button, messages.join("\n\n"));
        return;
      }
    }
    if (form.id === "bulk-form") {
      const selected = [...document.querySelectorAll(".skill-select:checked")].filter(input => !input.closest("tr")?.hidden).map(input => input.value);
      if (!selected.length) { event.preventDefault(); return; }
      document.getElementById("selected-ids").value = selected.join(",");
    }
    if (form.id === "repository-bulk-form" && !repositorySelectionChanged()) { event.preventDefault(); return; }
    form.dataset.submitting = "true";
    saving = true;
    // 送信ボタンの値をブラウザーが取得してから無効にする。
    window.setTimeout(() => {
      for (const control of form.querySelectorAll("button[type=submit]")) {
        control.disabled = true;
        if (control.dataset.busy) { control.dataset.originalLabel = control.textContent; control.textContent = control.dataset.busy; }
      }
    }, 0);
  });
  window.addEventListener("pageshow", () => {
    saving = false;
    for (const form of document.querySelectorAll("form[data-submitting]")) {
      delete form.dataset.submitting;
      for (const button of form.querySelectorAll("button[type=submit]")) { button.disabled = false; if (button.dataset.originalLabel) button.textContent = button.dataset.originalLabel; }
    }
    selectionChanged();
    repositorySelectionChanged();
  });
  const checks = [...document.querySelectorAll(".skill-select")];
  const selectAll = document.getElementById("select-all");
  const isShown = input => !input.closest("tr")?.hidden;
  let policyPending = false;
  let policyUncertain = false;
  // 絞り込み欄は狭い幅では折りたたむ（条件を指定中なら開いたまま）。広い幅では常に開く。
  // JavaScriptが無効なときは開いたままで、従来どおり使える。
  const filterFold = document.querySelector("[data-filter-fold]");
  if (filterFold) {
    const narrow = window.matchMedia("(max-width: 600px)");
    const filterActive = () => [...filterFold.querySelectorAll("input[name=q], input[name=tag], input[name=category]")].some(input => input.value.trim() !== "")
      || (filterFold.querySelector("select[name=status]")?.value ?? "present") !== "present";
    if (narrow.matches && !filterActive()) filterFold.open = false;
    narrow.addEventListener("change", event => { if (!event.matches) filterFold.open = true; });
  }
  // 一括変更は、行を選んでいる間だけ一覧の下端に固定の操作バーを出す。JavaScriptが無効なときは通常の位置に表示する。
  const bulkBar = document.getElementById("bulk-form");
  bulkBar?.classList.add("is-floating");
  // 狭い幅では入力欄を畳み、要約を押したときだけ開く。広い幅では常に開く。入力欄は畳んでも送信される。
  const bulkFields = bulkBar?.querySelector(".bulk-fields");
  if (bulkFields) {
    const narrowBar = window.matchMedia("(max-width: 600px)");
    bulkFields.open = !narrowBar.matches;
    narrowBar.addEventListener("change", event => { bulkFields.open = !event.matches; });
  }
  selectionChanged();
  function selectionChanged() {
    // 絞り込みで隠れた行は、選択・一括変更の対象にしない。
    const visibleChecks = checks.filter(isShown);
    const count = visibleChecks.filter(input => input.checked).length;
    if (bulkBar) bulkBar.hidden = count === 0;
    const label = document.getElementById("selection-count");
    if (label) label.textContent = t("selected", { count });
    const submit = document.getElementById("bulk-submit");
    if (submit) submit.disabled = count === 0 || policyPending || policyUncertain;
    if (selectAll) { selectAll.checked = count > 0 && count === visibleChecks.length; selectAll.indeterminate = count > 0 && count < visibleChecks.length; }
  }
  checks.forEach(input => input.addEventListener("change", selectionChanged));
  selectAll?.addEventListener("change", () => { checks.filter(isShown).forEach(input => { input.checked = selectAll.checked; }); selectionChanged(); });
  // 一覧の即時絞り込み: 表示中のページの行だけを、名前と説明で絞る。送信・ページ送りは従来どおりサーバー検索。
  // サーバー側（src/library/fuzzy.rs）と同じく、空白区切りの全語を小文字化して部分一致と曖昧一致で照合する（全角・半角は同一視しない）。
  const filterInput = document.querySelector("[data-filter-input]");
  const filterStatus = document.querySelector("[data-filter-status]");
  // 「/」で絞り込み欄へ移動する。入力中・修飾キー付き・変換中は何もしない。折りたたまれていれば開く。
  if (filterInput) {
    document.addEventListener("keydown", event => {
      if (event.key !== "/" || event.ctrlKey || event.metaKey || event.altKey || event.isComposing || event.defaultPrevented) return;
      const target = event.target;
      if (target instanceof Element && target.closest("input, textarea, select, [contenteditable]:not([contenteditable=false])")) return;
      event.preventDefault();
      if (filterFold) filterFold.open = true;
      filterInput.focus();
      filterInput.select();
    });
  }
  const filterRows = [...document.querySelectorAll(".table-wrap tbody tr")];
  if (filterInput && filterStatus && filterRows.length) {
    const haystacks = filterRows.map(row => ({
      name: (row.querySelector(".skill-name")?.textContent ?? "").toLowerCase(),
      description: (row.querySelector(".description")?.textContent ?? "").toLowerCase(),
    }));
    const compact = text => text.replace(/[^\p{Alphabetic}\p{N}]/gu, "");
    // 英数字の語は単語の先頭からだけ照合し、単語の境目をまたぐ偶然の一致（api と data-pipeline）を避ける。
    const joined = (word, text) => {
      const target = compact(word);
      if ([...target].length < 3) return false;
      if (!/^[\x00-\x7f]+$/.test(target)) return compact(text).includes(target);
      const tokens = text.split(/[^\p{Alphabetic}\p{N}]+/u);
      return tokens.some((_, i) => tokens.slice(i).join("").startsWith(target));
    };
    const joinedLong = (word, text) => [...compact(word)].length >= 5 && joined(word, text);
    // text の先頭（anywhere なら任意の位置）から始まる部分との編集距離が allowed 以下か。
    const within = (word, text, allowed, anywhere) => {
      let before = null;
      let column = Array.from({ length: word.length + 1 }, (_, i) => i);
      let previous = null;
      return [...text].some((c, index) => {
        const next = [anywhere ? 0 : index + 1];
        for (let i = 1; i <= word.length; i += 1) {
          let cost = Math.min(column[i - 1] + (word[i - 1] === c ? 0 : 1), column[i] + 1, next[i - 1] + 1);
          if (i > 1 && before && previous === word[i - 1] && word[i - 2] === c) cost = Math.min(cost, before[i - 2] + 1);
          next.push(cost);
        }
        before = column;
        column = next;
        previous = c;
        return next[word.length] <= allowed;
      });
    };
    const typo = (word, text) => {
      const letters = [...compact(word)];
      if (letters.length < 5) return false;
      const allowed = letters.length < 9 ? 1 : 2;
      if (!/^[\x00-\x7f]+$/.test(letters.join(""))) return within(letters, text, allowed, true);
      return [...text.split(/[^\p{Alphabetic}\p{N}]+/u), compact(text)].some(token => within(letters, token, allowed, false));
    };
    const abbreviation = (word, name) => {
      if (!/^[a-z0-9]{3,}$/.test(word)) return false;
      const letters = [...name];
      return letters.some((c, start) => {
        if (c !== word[0] || (start > 0 && /[\p{Alphabetic}\p{N}]/u.test(letters[start - 1]))) return false;
        let found = 0;
        letters.slice(start, start + word.length * 2).forEach(next => { if (next === word[found]) found += 1; });
        return found === word.length;
      });
    };
    const matches = (word, { name, description }) =>
      name.includes(word) || description.includes(word)
      || joined(word, name) || typo(word, name) || abbreviation(word, name)
      || joinedLong(word, description) || typo(word, description);
    const keyOf = value => value.split(/\s+/).filter(Boolean).map(word => word.toLowerCase()).join(" ");
    const baseKey = keyOf(filterInput.defaultValue);
    filterStatus.hidden = false;
    let applied = baseKey;
    let composing = false;
    let frame = 0;
    const update = (key) => {
      const words = key && key !== baseKey ? key.split(" ") : [];
      let shown = 0;
      filterRows.forEach((row, index) => {
        const match = words.every(word => matches(word, haystacks[index]));
        row.hidden = !match;
        if (match) shown += 1;
      });
      // 状態欄は常に場所を確保し、文言の出入りで下の要素が動かないようにする。
      filterStatus.textContent = !words.length ? "" : shown ? t("filter-count", { total: filterRows.length, count: shown }) : t("filter-none");
      selectionChanged();
    };
    function apply() {
      frame = 0;
      const key = keyOf(filterInput.value);
      if (key === applied) return;
      applied = key;
      update(key);
    }
    const schedule = () => {
      if (composing || frame) return;
      frame = requestAnimationFrame(apply);
    };
    filterInput.addEventListener("input", schedule);
    filterInput.addEventListener("compositionstart", () => { composing = true; });
    filterInput.addEventListener("compositionend", () => { composing = false; schedule(); });
    // ブラウザーが復元した入力値が、描画済みの行と食い違う場合に合わせる。
    apply();
  }
  // 保存後の数秒だけ「元に戻す」を出す。押すと直前の値へ戻し、通常の変更と同じ保存経路で送り直す。
  const undoTimers = new WeakMap();
  function clearUndo(anchor) {
    clearTimeout(undoTimers.get(anchor));
    undoTimers.delete(anchor);
    anchor.parentElement?.querySelector(":scope > .undo-button")?.remove();
  }
  function offerUndo(anchor, revert, refocus) {
    clearUndo(anchor);
    const button = document.createElement("button");
    button.type = "button";
    button.className = "small undo-button";
    button.textContent = t("undo");
    button.addEventListener("click", () => {
      if (revert() === false) return;
      clearUndo(anchor);
    });
    anchor.after(button);
    undoTimers.set(anchor, setTimeout(() => {
      const hadFocus = document.activeElement === button;
      clearUndo(anchor);
      if (hadFocus && refocus) refocus();
    }, 6000));
  }
  // 読み取りエラーの「該当行」入口（#line-N）: 編集欄のN行目を選び、見える位置へ移す。
  const lineEditor = document.querySelector("textarea#content");
  function gotoLine() {
    const match = /^#line-(\d+)$/.exec(window.location.hash);
    if (!match || !lineEditor) return;
    const line = Number(match[1]);
    const lines = lineEditor.value.split("\n");
    if (line < 1 || line > lines.length) return;
    const start = lines.slice(0, line - 1).reduce((sum, text) => sum + text.length + 1, 0);
    lineEditor.scrollIntoView({ block: "nearest" });
    lineEditor.focus({ preventScroll: true });
    lineEditor.setSelectionRange(start, start + lines[line - 1].length);
    const height = parseFloat(getComputedStyle(lineEditor).lineHeight) || 20;
    lineEditor.scrollTop = Math.max(0, (line - 1) * height - lineEditor.clientHeight / 3);
  }
  document.querySelectorAll("[data-goto-line]").forEach(link => {
    link.addEventListener("click", event => {
      event.preventDefault();
      history.replaceState(null, "", link.hash);
      gotoLine();
    });
  });
  window.addEventListener("hashchange", gotoLine);
  gotoLine();
  const policyForms = [...document.querySelectorAll(".codex-policy-form")];
  let policyNavigation = null;
  document.addEventListener("click", event => {
    if (!policyPending || event.button !== 0 || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!link || link.hasAttribute("download") || (link.target && link.target !== "_self")) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    policyNavigation ??= () => { window.location.assign(link.href); };
  }, true);
  document.addEventListener("submit", event => {
    if (!policyPending || !(event.target instanceof HTMLFormElement)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    const form = event.target;
    const button = event.submitter;
    policyNavigation ??= () => { if (button?.isConnected && !button.disabled) form.requestSubmit(button); else form.requestSubmit(); };
  }, true);
  // 一覧の行の呼び出しコマンドは、保存済みの使い方がコマンドを出す設定で、かつ公開中のときだけ見せる。
  // 名前は描画時に公開中だったスキルにだけ埋め込まれるため、非公開から公開にした行は再読込まで出ない。
  function refreshCommands(form) {
    const row = form.closest("tr");
    const block = row?.querySelector("[data-skill-commands]");
    const automaticOnlyBlock = row?.querySelector("[data-skill-commands-automatic-only]");
    if (!block && !automaticOnlyBlock) return;
    const mode = row.querySelector('.codex-policy-form select[name="mode"]')?.value;
    const published = row.querySelector('.publish-form input[name="published"]:checked')?.value;
    // 「自動選択のみ」はコマンドを隠せるクライアントを除いた別の欄を見せる。
    if (block) block.hidden = !mode || mode === "search" || mode === "automatic_only" || published !== "true";
    if (automaticOnlyBlock) automaticOnlyBlock.hidden = mode !== "automatic_only" || published !== "true";
  }
  function policyStatus(form, key) {
    form.dataset.policyStatus = key;
    form.querySelector(".codex-policy-status").textContent = t(key);
  }
  policyForms.forEach(form => {
    const modeStatus = form.querySelector(".codex-policy-status");
    let savedMode = form.querySelector('select[name="mode"]')?.value ?? "";
    let undoing = false;
    form.addEventListener("change", async event => {
      if (!(event.target instanceof HTMLSelectElement) || event.target.name !== "mode") return;
      if (policyPending || policyUncertain) return;
      const selected = event.target;
      const previousMode = savedMode;
      const isUndo = undoing;
      const active = document.activeElement;
      const hadFocus = form.contains(active) || active?.previousElementSibling === modeStatus;
      clearUndo(modeStatus);
      const body = new URLSearchParams(new FormData(form));
      const operation = crypto.randomUUID();
      try {
        sessionStorage.setItem(operationKey, JSON.stringify({ id: operation, complete: false }));
      } catch {
        policyUncertain = true;
        selected.value = "";
        policyForms.forEach(item => { clearUndo(item.querySelector(".codex-policy-status")); });
        policyForms.forEach(item => { item.querySelector("fieldset").disabled = true; });
        document.getElementById("policy-uncertain-warning").hidden = false;
        selectionChanged();
        policyStatus(form, "policy-unconfirmed");
        return;
      }
      body.set("operation", operation);
      policyPending = true;
      policyForms.forEach(item => { item.querySelector("fieldset").disabled = true; });
      selectionChanged();
      form.setAttribute("aria-busy", "true");
      policyStatus(form, "policy-saving");
      let uncertain = false;
      let syncFailed = false;
      try {
        const response = await fetch(form.action, { method: "POST", headers: { Accept: "application/json" }, body, keepalive: true });
        // 次の文書は完了後にもう一度取得する。古いGET応答との競合も防ぐ。
        const recorded = JSON.parse(sessionStorage.getItem(operationKey));
        if (!response.ok) throw new Error("Policy update failed");
        const sync = await response.json();
        if (typeof sync.enabled !== "boolean" || typeof sync.last_error !== "string") throw new Error("Invalid sync status");
        if (!sync.last_error && recorded?.id === operation) sessionStorage.setItem(operationKey, JSON.stringify({ id: operation, complete: true }));
        syncFailed = !!sync.last_error;
        const warning = document.getElementById("codex-sync-warning");
        if (warning) {
          warning.querySelector("#codex-sync-error").textContent = sync.last_error;
          warning.hidden = !sync.last_error;
        }
        policyForms.forEach(item => {
          if (item !== form && item.dataset.policyStatus && item.dataset.policyUncertain !== "true") {
            delete item.dataset.policyStatus;
            item.querySelector(".codex-policy-status").textContent = "";
          }
        });
        policyStatus(form, sync.last_error ? "policy-sync-failed" : !sync.enabled ? "policy-disabled" : "policy-saved");
        savedMode = selected.value;
        if (previousMode && !isUndo) {
          offerUndo(modeStatus, () => {
            if (policyPending || policyUncertain) return false;
            undoing = true;
            selected.value = previousMode;
            selected.dispatchEvent(new Event("change", { bubbles: true }));
            undoing = false;
          });
        }
      } catch {
        uncertain = true;
        policyUncertain = true;
        form.dataset.policyUncertain = "true";
        selected.value = "";
        policyForms.forEach(item => { clearUndo(item.querySelector(".codex-policy-status")); });
        policyStatus(form, "policy-unconfirmed");
        document.getElementById("policy-uncertain-warning").hidden = false;
      } finally {
        const next = policyNavigation;
        policyNavigation = null;
        policyPending = false;
        policyForms.forEach(item => { item.querySelector("fieldset").disabled = policyUncertain; });
        selectionChanged();
        form.removeAttribute("aria-busy");
        refreshCommands(form);
        if (!uncertain && hadFocus && (document.activeElement === document.body || document.activeElement === document.documentElement)) selected.focus({ preventScroll: true });
        if (!uncertain && !syncFailed && next) next();
      }
    });
  });
  // 一覧の「状態」列: 公開・非公開のラジオを選んだ時点で保存する。
  // 失敗したら選択を元に戻し、理由を行内に表示する（公開時はサーバーがファイルを再検証する）。
  document.querySelectorAll(".publish-form").forEach(form => {
    const fieldset = form.querySelector("fieldset");
    const status = form.querySelector(".publish-status");
    let saved = form.querySelector('input[name="published"]:checked')?.value ?? "";
    let undoing = false;
    const showStatus = (text, failed = false) => {
      status.textContent = text;
      status.classList.toggle("error-text", failed);
    };
    const refocusChecked = () => form.querySelector('input[name="published"]:checked')?.focus({ preventScroll: true });
    form.addEventListener("change", async event => {
      if (!(event.target instanceof HTMLInputElement) || event.target.name !== "published") return;
      const value = event.target.value;
      if (value === saved) return;
      const previous = saved;
      const isUndo = undoing;
      const active = document.activeElement;
      const hadFocus = form.contains(active) || active?.previousElementSibling === status;
      clearUndo(status);
      const body = new URLSearchParams(new FormData(form));
      fieldset.disabled = true;
      form.setAttribute("aria-busy", "true");
      showStatus(t("policy-saving"));
      try {
        const response = await fetch(form.action, { method: "POST", headers: { Accept: "application/json" }, body, keepalive: true });
        let result = {};
        try { result = await response.json(); } catch { /* 下で失敗として扱う。 */ }
        if (!response.ok || typeof result.published !== "boolean") throw new Error(typeof result.error === "string" ? result.error : `HTTP ${response.status}`);
        saved = value;
        // 切り替えた行を少しの間だけ示し、どこが変わったかを分かるようにする。
        const row = form.closest("tr");
        if (row) { row.classList.remove("just-changed"); void row.offsetWidth; row.classList.add("just-changed"); }
        const warning = document.getElementById("codex-sync-warning");
        if (warning && typeof result.last_error === "string") {
          warning.querySelector("#codex-sync-error").textContent = result.last_error;
          warning.hidden = !result.last_error;
        }
        showStatus(t(result.last_error ? "policy-sync-failed" : "policy-saved"));
        const before = form.querySelector(`input[name="published"][value="${previous}"]`);
        if (before && !isUndo) {
          offerUndo(status, () => {
            if (fieldset.disabled) return false;
            undoing = true;
            before.checked = true;
            before.dispatchEvent(new Event("change", { bubbles: true }));
            undoing = false;
          }, refocusChecked);
        }
      } catch (error) {
        // 保存できなかった選択は残さず、保存済みの状態へ戻す。
        form.querySelectorAll('input[name="published"]').forEach(input => { input.checked = input.value === saved; });
        showStatus(t("publish-failed") + (error.message ? " " + error.message : ""), true);
      } finally {
        fieldset.disabled = false;
        form.removeAttribute("aria-busy");
        refreshCommands(form);
        if (hadFocus && (document.activeElement === document.body || document.activeElement === document.documentElement)) refocusChecked();
      }
    });
  });
  const repositoryForm = document.getElementById("repository-bulk-form");
  function repositorySelectionChanged() {
    if (!repositoryForm) return false;
    const selected = [...repositoryForm.querySelectorAll(".repository-check:checked:not(:disabled)")];
    const count = selected.reduce((sum, input) => sum + Number(input.dataset.count), 0);
    const label = document.getElementById("repository-selection-count");
    label.textContent = t("repositories-selected", { groups: selected.length, count });
    label.hidden = false;
    const valid = selected.length > 0 && [...repositoryForm.querySelectorAll("select")].some(select => select.value !== "");
    document.getElementById("repository-bulk-submit").disabled = !valid || repositoryForm.dataset.submitting === "true";
    return valid;
  }
  repositoryForm?.addEventListener("change", repositorySelectionChanged);
  repositorySelectionChanged();
  document.querySelectorAll("button[data-preview]").forEach(button => {
    const form = button.form;
    const preview = document.getElementById("preview");
    if (!form || !preview) return;
    // JSなしでは新しいタブで開くため、既定の文言は「新しいタブでプレビュー」。JSで差し替えるここから更新の文言にする。
    if (button.dataset.previewLabel) button.textContent = button.dataset.previewLabel;
    const indicator = form.querySelector("[data-preview-status]");
    let running = false;
    let queued = false;
    async function updatePreview() {
      if (running) { queued = true; return; }
      running = true;
      preview.setAttribute("aria-busy", "true");
      if (indicator) indicator.hidden = false;
      try {
        do {
          queued = false;
          try {
            const response = await fetch(button.formAction, {
              method: "POST",
              mode: "same-origin",
              credentials: "same-origin",
              body: new URLSearchParams(new FormData(form))
            });
            if (!response.ok) throw new Error("Preview request failed");
            preview.innerHTML = await response.text();
          } catch {
            preview.textContent = t("preview-failed");
          }
        } while (queued && button.isConnected);
      } finally {
        running = false;
        preview.removeAttribute("aria-busy");
        if (indicator) indicator.hidden = true;
      }
    }
    // クリックは必須入力の検証をせずプレビューし、通常のフォーム送信は残す。
    button.addEventListener("click", event => {
      event.preventDefault();
      void updatePreview();
    });
  });

  // プレビューの翻訳: ブラウザー内蔵の Translator API で、この端末の中だけで翻訳する。
  // 編集欄・保存内容は触らず、#preview のテキストノードだけを差し替える（コードブロックは除く）。
  document.querySelectorAll("[data-translate-bar]").forEach(bar => {
    const preview = document.getElementById("preview");
    const sourceSelect = bar.querySelector("[data-translate-source]");
    const targetSelect = bar.querySelector("[data-translate-target]");
    const runButton = bar.querySelector("[data-translate-run]");
    const resetButton = bar.querySelector("[data-translate-reset]");
    const status = bar.querySelector("[data-translate-status]");
    if (!preview || !sourceSelect || !targetSelect || !runButton || !resetButton || !status) return;
    bar.hidden = false;
    const defaultNote = status.textContent;
    const say = text => { status.textContent = text; };
    if (!("Translator" in self)) {
      sourceSelect.disabled = true;
      targetSelect.disabled = true;
      runButton.disabled = true;
      say(t("translate-unsupported"));
      return;
    }
    const normalize = tag => {
      const lower = String(tag).toLowerCase();
      if (lower.startsWith("zh")) return /tw|hk|mo|hant/.test(lower) ? "zh-Hant" : "zh";
      return lower.split("-")[0];
    };
    const nameOf = tag => [...targetSelect.options].find(option => option.value === tag)?.textContent ?? tag;
    const initialTarget = normalize(document.documentElement.lang || "en");
    targetSelect.value = [...targetSelect.options].some(option => option.value === initialTarget) ? initialTarget : "en";
    let generation = 0;
    let refreshing = 0;
    let busy = false;
    let originals = null;
    let previousLang = null;
    const restoreLang = () => {
      if (previousLang === null) return;
      if (previousLang) preview.setAttribute("lang", previousLang); else preview.removeAttribute("lang");
      previousLang = null;
    };
    // 原文へ戻す。テキストは、まだ画面にあるノードだけを戻す。
    const restore = () => {
      generation++;
      if (originals) for (const { node, text } of originals) node.data = text;
      originals = null;
      restoreLang();
      resetButton.hidden = true;
    };
    // 「プレビューを更新」で #preview が差し替わったら、翻訳の状態を捨てる。
    new MutationObserver(() => {
      if (!originals && !busy) return;
      generation++;
      originals = null;
      busy = false;
      restoreLang();
      resetButton.hidden = true;
      runButton.disabled = false;
      say(defaultNote);
    }).observe(preview, { childList: true });
    const monitor = monitored => monitored.addEventListener("downloadprogress", event =>
      say(t("translate-downloading", { percent: Math.round(event.loaded * 100) })));
    const collect = () => {
      const walker = document.createTreeWalker(preview, NodeFilter.SHOW_TEXT, {
        acceptNode: node => node.data.trim() && !node.parentElement?.closest("pre, code, script, style")
          ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT
      });
      const nodes = [];
      while (walker.nextNode()) nodes.push(walker.currentNode);
      return nodes;
    };
    const translateChunk = async (translator, text) => {
      const [, lead, core, trail] = text.match(/^(\s*)([\s\S]*?)(\s*)$/);
      return core ? lead + await translator.translate(core) + trail : text;
    };
    // 長い文は、文の区切りで800字前後に分けて順に訳す。
    const translateText = async (translator, text) => {
      const limit = 800;
      if (text.length <= limit) return translateChunk(translator, text);
      const chunks = [];
      let current = "";
      for (const sentence of text.match(/[^。！？.!?\n]+[。！？.!?]*\s*|\n+/g) ?? [text]) {
        if (current && current.length + sentence.length > limit) { chunks.push(current); current = ""; }
        current += sentence;
        while (current.length > limit) { chunks.push(current.slice(0, limit)); current = current.slice(limit); }
      }
      if (current) chunks.push(current);
      let result = "";
      for (const chunk of chunks) result += await translateChunk(translator, chunk);
      return result;
    };
    const detectSource = async nodes => {
      if (!("LanguageDetector" in self) || await LanguageDetector.availability() === "unavailable") return null;
      const detector = await LanguageDetector.create({ monitor });
      try {
        const [best] = await detector.detect(nodes.map(node => node.data).join("\n").slice(0, 2000));
        return best && best.detectedLanguage !== "und" ? normalize(best.detectedLanguage) : null;
      } finally {
        detector.destroy?.();
      }
    };
    async function run() {
      if (busy) return;
      if (originals) restore();
      const mine = ++generation;
      const nodes = collect();
      if (nodes.length === 0) { say(t("translate-empty")); return; }
      busy = true;
      runButton.disabled = true;
      let translator = null;
      try {
        const target = targetSelect.value;
        const source = sourceSelect.value || await detectSource(nodes);
        if (generation !== mine) return;
        if (!source) { say(t("translate-detect-failed")); return; }
        if (source === target) { say(t("translate-same", { language: nameOf(source) })); return; }
        const options = { sourceLanguage: source, targetLanguage: target };
        if (await Translator.availability(options) === "unavailable") { say(t("translate-pair-unavailable")); return; }
        if (generation !== mine) return;
        translator = await Translator.create({ ...options, monitor });
        const translated = [];
        for (const node of nodes) {
          say(t("translate-running", { done: translated.length, total: nodes.length }));
          translated.push(await translateText(translator, node.data));
          if (generation !== mine) return;
        }
        // すべて訳せてから差し替えるので、途中で失敗しても原文のまま残る。
        originals = nodes.map(node => ({ node, text: node.data }));
        nodes.forEach((node, index) => { node.data = translated[index]; });
        previousLang = preview.getAttribute("lang") ?? "";
        preview.setAttribute("lang", target);
        resetButton.hidden = false;
        say(t("translate-done", { language: nameOf(target) }));
      } catch {
        if (generation === mine) say(t("translate-failed"));
      } finally {
        translator?.destroy?.();
        if (generation === mine) { busy = false; runButton.disabled = false; }
      }
    }
    // 組み合わせが分かっているときは、使えない組み合わせを先に知らせる。
    async function refresh() {
      const mine = ++refreshing;
      if (busy) return;
      runButton.disabled = false;
      say(defaultNote);
      const source = sourceSelect.value;
      const target = targetSelect.value;
      if (!source) return;
      if (source === target) { say(t("translate-same", { language: nameOf(source) })); return; }
      try {
        const availability = await Translator.availability({ sourceLanguage: source, targetLanguage: target });
        if (mine !== refreshing || busy) return;
        if (availability === "unavailable") { runButton.disabled = true; say(t("translate-pair-unavailable")); }
      } catch { /* 実行時に結果を知らせる。 */ }
    }
    runButton.addEventListener("click", () => { void run(); });
    resetButton.addEventListener("click", () => { restore(); say(t("translate-restored")); runButton.focus(); });
    sourceSelect.addEventListener("change", () => { void refresh(); });
    targetSelect.addEventListener("change", () => { void refresh(); });
  });

  // 狭い幅ではフォルダーの枠を畳み、一覧を先に見せる。広い幅では常に開く。
  // 空の状態や入力済みの値があるときは、狭い幅でも開いたままにする。
  document.querySelectorAll("[data-sidebar-fold]").forEach(fold => {
    const narrow = matchMedia("(max-width: 960px)");
    const sync = () => { fold.open = !narrow.matches || fold.hasAttribute("data-keep-open"); };
    sync();
    narrow.addEventListener("change", sync);
  });

  // 「＋ フォルダーを追加」「参照…」: Skilvella本体にOS標準のフォルダー選択ダイアログを開かせる。
  // ブラウザーからは絶対パスを取得できないため、選んだパスはサーバーから受け取る。
  // ダイアログを開けない環境（SSH接続など）では、パスの直接入力欄を開いて案内する。
  document.querySelectorAll("[data-folder-browse]").forEach(button => {
    const form = button.form;
    const input = form?.querySelector("[data-folder-path]");
    const csrf = form?.querySelector('input[name="csrf"]')?.value;
    if (!form || !input || !csrf) return;
    const manual = form.querySelector("[data-folder-manual]");
    const status = form.querySelector("[data-folder-status]");
    button.hidden = false;
    // ダイアログで選べる場合は直接入力欄を畳む（入力済みの値が戻されたときは開いたままにする）。
    if (manual && !input.value && !status?.textContent) manual.open = false;
    const showStatus = key => { if (status) status.textContent = key ? t(key) : ""; };
    button.addEventListener("click", async () => {
      if (button.disabled || form.dataset.submitting === "true") return;
      button.disabled = true;
      button.setAttribute("aria-busy", "true");
      showStatus("folder-dialog-opening");
      try {
        const response = await fetch("/dialog/folder", {
          method: "POST",
          headers: { Accept: "application/json" },
          body: new URLSearchParams({ csrf }),
          cache: "no-store",
        });
        let result = {};
        try { result = await response.json(); } catch { /* 下で未対応として扱う。 */ }
        if (typeof result.path === "string" && result.path) {
          input.value = result.path;
          showStatus("");
          // 追加フォームは選んだ時点で登録まで進める。場所の変更は内容を確認してから送信する。
          if (button.hasAttribute("data-submit")) form.requestSubmit();
          else input.focus();
          return;
        }
        if (result.cancelled) { showStatus(""); return; }
        showStatus(result.busy ? "folder-dialog-busy" : "folder-dialog-unavailable");
      } catch {
        showStatus("folder-dialog-unavailable");
      } finally {
        button.disabled = false;
        button.removeAttribute("aria-busy");
      }
      if (manual) manual.open = true;
      input.focus();
    });
  });

  const updates = document.querySelector("[data-updates]");
  if (updates) {
    const checkButton = updates.querySelector("[data-update-check]");
    const installButton = updates.querySelector("[data-update-install]");
    const status = updates.querySelector("[data-update-status]");
    let busy = false;
    let info = null;
    function updateStatus(key, values = {}, detail = "") {
      status.textContent = t(key, values) + (detail ? " " + detail : "");
    }
    async function requestUpdate(action) {
      const response = await fetch(`/settings/updates/${action}`, {
        method: "POST",
        body: new URLSearchParams({ csrf: updates.dataset.csrf }),
        headers: { Accept: "application/json" },
        // 適用中は通信だけを打ち切って失敗表示にしない。サーバー側の結果を待つ。
        signal: action === "check" ? AbortSignal.timeout(45000) : undefined,
      });
      let result;
      try { result = await response.json(); } catch { throw new Error(`HTTP ${response.status}`); }
      if (!response.ok) {
        const error = new Error(typeof result.error === "string" ? result.error : `HTTP ${response.status}`);
        // アプリの再起動でトークンが変わった古い画面。接続の問題ではないため案内だけを表示する。
        error.reload = result.reload === true;
        throw error;
      }
      return result;
    }
    async function checkForUpdates() {
      if (busy) return;
      busy = true;
      info = null;
      checkButton.disabled = true;
      installButton.hidden = true;
      updateStatus("update-checking");
      try {
        const result = await requestUpdate("check");
        if (typeof result.available !== "boolean" || typeof result.supported !== "boolean" || typeof result.latest_version !== "string") throw new Error("Invalid update response");
        info = result;
        updateStatus(result.available ? "update-available" : "update-current", { version: result.latest_version });
        if (!result.supported) updateStatus("update-unsupported");
        installButton.hidden = !(result.available && result.supported);
        installButton.disabled = false;
      } catch (error) {
        info = null;
        installButton.hidden = true;
        if (error.reload) status.textContent = error.message;
        else updateStatus("update-check-failed", {}, error.message);
      } finally {
        busy = false;
        checkButton.disabled = false;
      }
    }
    // 更新のインストール後、アプリは同じURLで再起動する。設定画面を短い間隔で取得し、
    // 起動中の版（data-version）が更新前から変わったら再読み込みする。再起動中の
    // 接続失敗は待機の一部として扱い、上限時間を過ぎたら手動の再読み込みを案内する。
    async function reloadWhenRestarted(expected) {
      const previous = updates.dataset.version;
      const deadline = Date.now() + 180000;
      while (Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 2000));
        try {
          const response = await fetch("/settings", { cache: "no-store", signal: AbortSignal.timeout(5000) });
          if (!response.ok) continue;
          const page = new DOMParser().parseFromString(await response.text(), "text/html");
          const running = page.querySelector("[data-updates]")?.dataset.version;
          if (running && running !== previous && (!expected || running === expected)) {
            window.location.reload();
            return;
          }
        } catch { /* 再起動中は接続できないため、そのまま待つ。 */ }
      }
      updateStatus("update-reload-manual");
    }
    checkButton.addEventListener("click", () => { void checkForUpdates(); });
    installButton.addEventListener("click", () => {
      if (busy || !info?.available || !info.supported || pendingConfirmation) return;
      pendingConfirmation = installButton;
      void (async () => {
        try {
          if (!await askConfirmation(t("update-confirm"))) return;
          busy = true;
          checkButton.disabled = true;
          installButton.disabled = true;
          updateStatus("update-downloading");
          await requestUpdate("install");
          updateStatus("update-restarting");
          // 再起動後の新しい版が同じURLで応答したら、自動で画面を読み込み直す。
          await reloadWhenRestarted(info.latest_version);
        } catch (error) {
          info = null;
          installButton.hidden = true;
          busy = false;
          checkButton.disabled = false;
          if (error.reload) status.textContent = error.message;
          else updateStatus("update-install-failed", {}, error.message);
        } finally {
          pendingConfirmation = null;
        }
      })();
    });
    if (new URLSearchParams(window.location.search).get("check_updates") === "1") {
      const location = new URL(window.location.href);
      location.searchParams.delete("check_updates");
      window.history.replaceState(null, "", location);
      void checkForUpdates();
    }
  }
})();
