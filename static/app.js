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
  // IMEの変換確定のキー入力は、一部のブラウザーでは isComposing が false で keyCode が 229 になる。
  const isComposing = event => event.isComposing || event.keyCode === 229;
  // 欄を操作不可にし、元に戻す関数を返す。最初から disabled の欄は戻すときも有効にしない。
  const lockControls = controls => {
    const locked = [...controls].filter(control => !control.disabled);
    locked.forEach(control => { control.disabled = true; });
    return () => locked.forEach(control => { control.disabled = false; });
  };
  const saveOnChangeForms = "form[data-save-on-change]:not(.codex-policy-form):not([data-async-save])";
  const unlockSubmitted = [];
  // 設定の保存ボタンは出さない。チェック・選択は切り替えたとき、文字入力は確定したときに送る。
  // 行と詳細の非同期保存は、送信せずに専用の処理で保存する（二重送信を防ぐ）。
  document.querySelectorAll(saveOnChangeForms).forEach(form => {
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
      if (event.key !== "Enter" || isComposing(event)) return;
      if (!(event.target instanceof HTMLInputElement)) return;
      if (event.target.type === "checkbox" || event.target.type === "radio") return;
      event.preventDefault();
      save();
    });
  });
  const operationKey = "skilvella-policy-operation";
  async function refreshPolicyDisplay(restored = false) {
    if (document.querySelector("form[data-editor]")) {
      const form = document.querySelector("form.codex-policy-form");
      if (form) {
        const response = await fetch(form.action.replace(/\/codex$/, ""), { cache: "no-store" });
        if (!response.ok) throw new Error("Cannot refresh policy");
        const page = new DOMParser().parseFromString(await response.text(), "text/html");
        const latest = page.querySelector('form.codex-policy-form select[name="mode"]');
        if (!latest) throw new Error("Cannot refresh policy");
        const select = form.querySelector('select[name="mode"]');
        select.value = latest.value;
        select.dataset.saved = latest.value;
        if (restored) policyForms.forEach(item => { item.querySelector("fieldset").disabled = false; });
        applyStoredMetadata?.(page);
        policyUncertain = false;
        delete form.dataset.policyUncertain;
        delete form.dataset.policyStatus;
        form.querySelector(".codex-policy-status").textContent = "";
        form.querySelector("#policy-uncertain-warning").hidden = true;
        form.querySelector("fieldset").disabled = false;
        showSyncError(page.getElementById("codex-sync-error")?.textContent ?? "");
        void refreshDetail();
      }
      document.documentElement.classList.remove("policy-restoring");
      showRecoveryNotice();
    } else if (window.location.pathname === "/" || window.location.pathname === "/settings") {
      // GETの画面だけを取り直す。同じURLへの置き換えは「#」付きだと再読み込みにならない。
      window.location.reload();
    } else {
      // POSTの結果画面は移動も再送もしない。復元した画面の古い方式は見せない。
      if (restored && policyForms.length) policyUnconfirmed();
      document.documentElement.classList.remove("policy-restoring");
      showRecoveryNotice();
    }
  }
  function blankPolicies() {
    policyForms.forEach(form => {
      form.querySelector('select[name="mode"]').value = "";
      form.querySelector("fieldset").disabled = true;
    });
  }
  // 保存結果を確かめられないときも本体は隠さず、古い方式を消して理由を出す。
  function policyUnconfirmed() {
    policyUncertain = true;
    blankPolicies();
    document.documentElement.classList.remove("policy-restoring");
    const warning = document.getElementById("policy-uncertain-warning");
    if (warning) {
      warning.hidden = false;
      const status = document.querySelector("form[data-editor]") && document.querySelector(".codex-policy-status");
      if (status) status.textContent = t("policy-unconfirmed");
    } else {
      showNotice("policy-unconfirmed");
    }
    selectionChanged();
  }
  window.addEventListener("skilvella:restore-policies", () => {
    void (async () => {
      // 復元された文書でも記録を読み直す。
      let record;
      try { record = sessionStorage.getItem(operationKey); } catch { await refreshPolicyDisplay(true); return; }
      if (record) await recoverPolicyOperation(true);
      else await refreshPolicyDisplay(true);
    })().catch(policyUnconfirmed);
  });
  async function recoverPolicyOperation(restored = false) {
      try {
        const recovery = JSON.parse(sessionStorage.getItem(operationKey));
        if (!recovery || typeof recovery.id !== "string") throw new Error("Invalid operation");
        // 読み込みを始める前に完了していた保存は、この画面に反映されているので取り直さない。
        if (recovery.complete && !restored && recovery.at < performance.timeOrigin) {
          sessionStorage.removeItem(operationKey);
          document.documentElement.classList.remove("policy-restoring");
          showRecoveryNotice();
          return;
        }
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
          const response = await fetch("/settings/policy-operations/" + encodeURIComponent(recovery.id), { method: "POST", headers: { Accept: "application/json" }, body: new URLSearchParams({ csrf }), cache: "no-store" });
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
        await refreshPolicyDisplay(restored);
      } catch {
        policyUnconfirmed();
      }
  }
  function showSyncError(text) {
    const warning = document.getElementById("codex-sync-warning");
    if (!warning) return;
    warning.querySelector("#codex-sync-error").textContent = text;
    warning.hidden = !text;
  }
  // 詳細で保存した後は、状態の印と呼び出しコマンドだけを差し替える。本文・位置・フォーカスには触らない。
  let detailGeneration = 0;
  async function refreshDetail() {
    const generation = ++detailGeneration;
    try {
      // 保存や復元の結果画面のURLはGETできないため、方式フォームの送信先から詳細のURLを作る。
      const form = document.querySelector("form.codex-policy-form");
      const response = await fetch(form ? form.action.replace(/\/codex$/, "") : window.location.pathname, { cache: "no-store" });
      if (!response.ok) return;
      const page = new DOMParser().parseFromString(await response.text(), "text/html");
      if (generation !== detailGeneration) return;
      for (const selector of [".heading-actions .badge", ".command-box"]) {
        const latest = page.querySelector(selector);
        if (latest) document.querySelector(selector)?.replaceWith(latest);
      }
      addCopyButtons();
    } catch { /* 保存結果は表示済み。次の読み込みで最新になる。 */ }
  }
  function showNotice(key) {
    const notice = document.createElement("div");
    notice.className = "notice warning";
    notice.setAttribute("role", "alert");
    notice.textContent = t(key);
    document.querySelector("main").prepend(notice);
  }
  function showRecoveryNotice() {
  try {
    if (sessionStorage.getItem("skilvella-policy-cancelled")) {
      const message = sessionStorage.getItem("skilvella-policy-cancelled");
      sessionStorage.removeItem("skilvella-policy-cancelled");
      showNotice(message);
    }
  } catch { /* ストレージを利用できない場合、保存操作側で停止する。 */ }
  }
  showRecoveryNotice();
  document.querySelectorAll("[data-mcp-address]").forEach(element => {
    element.textContent = `${window.location.origin}/mcp`;
  });
  const copyTimers = new WeakMap();
  function addCopyButtons() {
    document.querySelectorAll("[data-mcp-address], .command-box code.command").forEach(code => {
      if (code.nextElementSibling?.classList.contains("copy-button")) return;
      const button = document.createElement("button");
      button.type = "button";
      button.className = "small copy-button";
      button.textContent = t("copy");
      button.setAttribute("aria-label", `${t("copy")} ${code.textContent}`);
      const status = document.createElement("span");
      status.className = "copy-status";
      status.setAttribute("role", "status");
      button.addEventListener("click", async () => {
        clearTimeout(copyTimers.get(button));
        try {
          await navigator.clipboard.writeText(code.textContent);
          status.textContent = t("copied");
        } catch {
          window.getSelection()?.selectAllChildren(code);
          status.textContent = t("copy-failed");
        }
        copyTimers.set(button, setTimeout(() => { status.textContent = ""; }, 4000));
      });
      code.after(button, status);
    });
  }
  addCopyButtons();
  // 時刻はサーバーがUTCで出す。表示言語の現地時刻に直す。
  const timeFormat = new Intl.DateTimeFormat(document.documentElement.lang, { dateStyle: "medium", timeStyle: "medium" });
  document.querySelectorAll("time[data-local-time]").forEach(element => {
    const date = new Date(element.dateTime);
    if (!Number.isNaN(date.getTime())) element.textContent = timeFormat.format(date);
  });
  const editor = document.querySelector("form[data-editor]");
  let dirty = editor?.dataset.dirty === "true";
  let saving = false;
  editor?.addEventListener("input", () => {
    dirty = true;
    const status = document.getElementById("edit-state");
    if (status) status.textContent = t("dirty");
  });
  // 「戻る」で復元された入力は input イベントが来ないため、復元の後に既定値と比べる。
  const lines = text => text.replace(/\r\n?/g, "\n");
  const restoredEdit = field => field instanceof HTMLSelectElement
    ? [...field.options].some(option => option.defaultSelected) && !field.selectedOptions[0]?.defaultSelected
    : field.type !== "hidden" && lines(field.value) !== lines(field.defaultValue);
  window.addEventListener("pageshow", () => {
    if (!editor || ![...editor.querySelectorAll("input, textarea, select")].some(restoredEdit)) return;
    dirty = true;
    const status = document.getElementById("edit-state");
    if (status) status.textContent = t("dirty");
  });
  if (editor?.action.endsWith("/content")) {
    editor.addEventListener("keydown", event => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "s") return;
      event.preventDefault();
      if (isComposing(event) || editor.dataset.submitting === "true") return;
      editor.requestSubmit(editor.querySelector("button.primary"));
    });
  }
  window.addEventListener("beforeunload", event => {
    if (dirty && !saving) { event.preventDefault(); event.returnValue = ""; }
  });
  const confirmationDialog = document.createElement("dialog");
  confirmationDialog.className = "confirmation-dialog";
  confirmationDialog.setAttribute("aria-labelledby", "confirmation-title");
  confirmationDialog.setAttribute("aria-describedby", "confirmation-message");
  const confirmationTitle = document.createElement("h2");
  confirmationTitle.id = "confirmation-title";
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
  confirmationActions.append(cancelButton, confirmButton);
  confirmationDialog.append(confirmationTitle, confirmationMessage, confirmationActions);
  document.body.append(confirmationDialog);
  cancelButton.addEventListener("click", () => confirmationDialog.close("cancel"));
  confirmButton.addEventListener("click", () => confirmationDialog.close("confirm"));
  confirmationDialog.addEventListener("cancel", event => {
    event.preventDefault();
    confirmationDialog.close("cancel");
  });
  // 題と確定ボタンは何をするかを言う。取り消せない削除・上書きは危険色にする。
  function askConfirmation({ message, title, action, danger = false }) {
    const previousFocus = document.activeElement;
    confirmationTitle.textContent = title;
    confirmationMessage.textContent = message;
    confirmButton.textContent = action;
    confirmButton.className = danger ? "destructive" : "primary";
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
  async function confirmSubmission(form, button, options) {
    pendingConfirmation = form;
    try {
      if (!await askConfirmation(options) || !form.isConnected) return;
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
        if (await askConfirmation({ message: t("discard-navigation"), title: t("discard-title"), action: t("discard-move") })) {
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
      const options = { title: t("discard-title"), action: t("discard-continue") };
      if (dirty && form !== editor) messages.push(t("discard-operation"));
      const confirmation = button?.dataset.confirm || form.dataset.confirm;
      if (confirmation) {
        messages.push(confirmation + (form.dataset.confirmCount ? `\n${t("eligible")} ${form.dataset.confirmCount}` : ""));
        options.title = form.dataset.confirmTitle;
        options.action = form.dataset.confirmAction;
        options.danger = "confirmDanger" in form.dataset;
      }
      if (messages.length) {
        event.preventDefault();
        void confirmSubmission(form, button, { ...options, message: messages.join("\n\n") });
        return;
      }
    }
    if (form.id === "bulk-form") {
      const selected = allScope ? [] : [...document.querySelectorAll(".skill-select:checked")].filter(input => !input.closest("tr")?.hidden).map(input => input.value);
      if ((!allScope && !selected.length) || !bulkChanged()) { event.preventDefault(); return; }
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
      // 応答前の次の切り替えは送られず捨てられるため、送る値が決まった後で欄も止める。
      if (form.matches(saveOnChangeForms)) unlockSubmitted.push(lockControls(form.elements));
    }, 0);
  });
  window.addEventListener("pageshow", () => {
    saving = false;
    allScope = false;
    unlockSubmitted.splice(0).forEach(unlock => unlock());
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
  // 詳細の管理情報を、取得し直したページの保存済みの値へ合わせる。
  let applyStoredMetadata = null;
  // 「条件に合う全件」を選んでいるか。行の選択を1つでも変えるとページ内の選択に戻る。
  let allScope = false;
  // 絞り込み欄は狭い幅では折りたたむ（条件を指定中なら開いたまま）。広い幅では常に開く。
  // JavaScriptが無効なときは開いたままで、従来どおり使える。
  const filterFold = document.querySelector("[data-filter-fold]");
  if (filterFold) {
    const narrow = window.matchMedia("(max-width: 600px)");
    const filterActive = () => [...filterFold.querySelectorAll("input[name=q], input[name=tag], input[name=category]")].some(input => input.value.trim() !== "")
      || (filterFold.querySelector("select[name=status]")?.value ?? "present") !== "present"
      || (filterFold.querySelector("select[name=policy]")?.value ?? "") !== "";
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
  if (bulkBar) {
    // 固定表示のバーがフォーカス先を覆わないよう、高さを下端のスクロール余白にする。
    new ResizeObserver(() => {
      const height = bulkBar.offsetHeight;
      document.documentElement.style.setProperty("--bulk-bar-height", height ? `${height + 24}px` : "0px");
    }).observe(bulkBar);
    bulkBar.addEventListener("input", selectionChanged);
    bulkBar.addEventListener("change", selectionChanged);
  }
  document.getElementById("selection-clear")?.addEventListener("click", () => {
    checks.forEach(input => { input.checked = false; });
    allScope = false;
    selectionChanged();
    selectAll?.focus();
  });
  document.getElementById("select-scope")?.addEventListener("click", () => {
    allScope = true;
    selectionChanged();
    document.getElementById("selection-clear")?.focus();
  });
  selectionChanged();
  // 画面内にあるがバーの下に隠れる移動先は、scroll-paddingだけでは送られないため自分で送る。
  const tableWrap = document.querySelector(".table-wrap");
  function revealCovered(target) {
    if (!bulkBar || bulkBar.hidden || !(target instanceof Element) || !tableWrap?.contains(target) || !target.matches(":focus-visible")) return;
    const covered = target.getBoundingClientRect().bottom - bulkBar.getBoundingClientRect().top;
    if (covered > 0) window.scrollBy({ top: covered + 8, behavior: "instant" });
  }
  tableWrap?.addEventListener("focusin", event => revealCovered(event.target));
  // 一括変更は、公開状態・タグ・呼び出し方式のどれかを指定してから適用できる。
  function bulkChanged() {
    if (!bulkBar) return false;
    return [...bulkBar.querySelectorAll("select")].some(select => select.value !== "")
      || (bulkBar.querySelector('input[name="tags"]')?.value ?? "").split(/[,，、\n]/).some(tag => tag.trim() !== "");
  }
  function selectionChanged() {
    // 絞り込みで隠れた行は、選択・一括変更の対象にしない。
    const visibleChecks = checks.filter(isShown);
    const count = visibleChecks.filter(input => input.checked).length;
    const barWasHidden = bulkBar?.hidden;
    if (bulkBar) bulkBar.hidden = count === 0;
    const label = document.getElementById("selection-count");
    if (label) label.textContent = t("selected", { count });
    // 即時絞り込みの最中は、表示していない条件で全件を選ばせない。
    const filtering = filterFold && (filterFold.querySelector("input[name=q]")?.value ?? "") !== (filterFold.querySelector("input[name=q]")?.defaultValue ?? "");
    const scopeButton = document.getElementById("select-scope");
    if (allScope && (filtering || count !== checks.length)) allScope = false;
    if (scopeButton) {
      scopeButton.hidden = allScope || filtering || count !== checks.length;
      document.getElementById("scope-count").hidden = !allScope;
    }
    if (label) label.hidden = allScope;
    const scope = document.getElementById("bulk-scope");
    if (scope) { scope.disabled = !allScope; document.getElementById("bulk-expected").disabled = !allScope; }
    const changed = bulkChanged();
    const reason = document.getElementById("bulk-reason");
    if (reason) reason.hidden = changed;
    const submit = document.getElementById("bulk-submit");
    if (submit) submit.disabled = count === 0 || !changed || policyPending || policyUncertain;
    if (selectAll) { selectAll.checked = count > 0 && count === visibleChecks.length; selectAll.indeterminate = count > 0 && count < visibleChecks.length; }
    // バーが現れた時点で、フォーカス中の欄を覆っていないか確かめる（focusinは起きない）。
    if (barWasHidden && count > 0) revealCovered(document.activeElement);
  }
  checks.forEach(input => input.addEventListener("change", () => { allScope = false; selectionChanged(); }));
  selectAll?.addEventListener("change", () => { allScope = false; checks.filter(isShown).forEach(input => { input.checked = selectAll.checked; }); selectionChanged(); });
  // 一覧の即時絞り込み: 表示中のページの行だけを、名前と説明で絞る。送信・ページ送りは従来どおりサーバー検索。
  // サーバー側（src/library/fuzzy.rs）と同じく、空白区切りの全語を小文字化して部分一致と曖昧一致で照合する（全角・半角は同一視しない）。
  const filterInput = document.querySelector("[data-filter-input]");
  const filterStatus = document.querySelector("[data-filter-status]");
  // 「/」で絞り込み欄へ移動する。入力中・修飾キー付き・変換中は何もしない。折りたたまれていれば開く。
  if (filterInput) {
    document.addEventListener("keydown", event => {
      if (event.key !== "/" || event.ctrlKey || event.metaKey || event.altKey || isComposing(event) || event.defaultPrevented) return;
      const target = event.target;
      // 文字を打つ欄では「/」を入力させる。チェックボックスとラジオでは効く。
      if (target instanceof Element && target.closest("input:not([type=checkbox]):not([type=radio]), textarea, select, [contenteditable]:not([contenteditable=false])")) return;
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
    const tableWrap = document.querySelector(".table-wrap");
    const filterEmpty = document.querySelector("[data-filter-empty]");
    const serverSearch = document.querySelector("[data-server-search]");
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
      // 0件なら表の位置に、該当があれば状態欄の横に、サーバー検索の入口を出す。
      const none = words.length > 0 && !shown;
      tableWrap.hidden = none;
      filterEmpty.hidden = !none;
      serverSearch.hidden = !(words.length && shown);
      selectionChanged();
    };
    function apply() {
      frame = 0;
      const key = keyOf(filterInput.value);
      selectionChanged();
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
      const hadFocus = document.activeElement === button;
      // 押したボタンは消えるため、先にフォーカスを操作した欄へ返す（保存中の欄は移せなくなる）。
      if (hadFocus && refocus) refocus();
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
    const match = /^#line-(\d+)(?:-(\d+))?$/.exec(window.location.hash);
    if (!match || !lineEditor) return;
    const line = Number(match[1]);
    const lines = lineEditor.value.split("\n");
    const last = Math.min(lines.length, Math.max(line, Number(match[2] ?? line)));
    if (line < 1 || line > lines.length) return;
    const start = lines.slice(0, line - 1).reduce((sum, text) => sum + text.length + 1, 0);
    lineEditor.scrollIntoView({ block: "nearest" });
    lineEditor.focus({ preventScroll: true });
    lineEditor.setSelectionRange(start, start + lines.slice(line - 1, last).join("\n").length);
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
  const uncertainReload = document.querySelector("#policy-uncertain-warning [data-reload]");
  // 詳細では本文を失わないよう、再読み込みせずに保存結果を確かめ直す。
  uncertainReload?.addEventListener("click", () => {
    if (editor) window.dispatchEvent(new Event("skilvella:restore-policies"));
    else reloadList();
  });
  // POSTの結果画面で再読み込みすると同じ操作を再送するため、一覧を開き直す。
  function reloadList() {
    if (window.location.pathname === "/" || window.location.pathname === "/settings") window.location.reload();
    else window.location.assign("/");
  }
  // 一覧の下の方の行で失敗しても操作できるよう、同じボタンを操作した行にも出す。
  function offerReload(form) {
    if (!uncertainReload || form.querySelector("[data-reload]")) return;
    const button = uncertainReload.cloneNode(true);
    button.addEventListener("click", reloadList);
    form.querySelector(".codex-policy-status").after(button);
  }
  // 保存の完了前の移動・送信は、完了後に行う。
  let policyNavigation = null;
  let metadataPending = false;
  let navigationBlocked = false;
  function resumeNavigation(saved) {
    // 同時に進む保存のどれかが失敗したら、後で成功があっても予約した移動は行わない。
    if (!saved) navigationBlocked = true;
    if (policyPending || metadataPending) return;
    const next = navigationBlocked ? null : policyNavigation;
    navigationBlocked = false;
    policyNavigation = null;
    next?.();
  }
  document.addEventListener("click", event => {
    if (!(policyPending || metadataPending) || event.button !== 0 || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!link || link.hasAttribute("download") || (link.target && link.target !== "_self")) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    // click() で出し直し、未保存の本文の確認を通す。
    policyNavigation ??= () => { link.click(); };
  }, true);
  document.addEventListener("submit", event => {
    if (!(policyPending || metadataPending) || !(event.target instanceof HTMLFormElement) || event.target.matches("[data-async-save]")) return;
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
    const modeSelect = form.querySelector('select[name="mode"]');
    // ブラウザーが復元した入力値ではなく、サーバーが描いた既定の選択を保存済みとする。
    modeSelect.dataset.saved ??= [...modeSelect.options].find(option => option.defaultSelected)?.value ?? modeSelect.value;
    let undoing = false;
    form.addEventListener("change", async event => {
      if (!(event.target instanceof HTMLSelectElement) || event.target.name !== "mode") return;
      if (policyPending || policyUncertain) return;
      const selected = event.target;
      const previousMode = selected.dataset.saved;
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
        offerReload(form);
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
        if (!response.ok) {
          const failure = await response.json().catch(() => ({}));
          throw Object.assign(new Error("Policy update failed"), { advice: failure.reload === true ? failure.error : "" });
        }
        const sync = await response.json();
        if (typeof sync.enabled !== "boolean" || typeof sync.last_error !== "string") throw new Error("Invalid sync status");
        if (!sync.last_error && recorded?.id === operation) sessionStorage.setItem(operationKey, JSON.stringify({ id: operation, complete: true, at: Date.now() }));
        syncFailed = !!sync.last_error;
        showSyncError(sync.last_error);
        policyForms.forEach(item => {
          if (item !== form && item.dataset.policyStatus && item.dataset.policyUncertain !== "true") {
            delete item.dataset.policyStatus;
            item.querySelector(".codex-policy-status").textContent = "";
          }
        });
        // 「MCP検索だけで使う」を選んでいれば、同期先がないことは知らせない。
        policyStatus(form, sync.last_error ? "policy-sync-failed" : !sync.enabled && !sync.search_only ? "policy-disabled" : "policy-saved");
        selected.dataset.saved = selected.value;
        if (previousMode && !isUndo) {
          offerUndo(modeStatus, () => {
            if (policyPending || policyUncertain) return false;
            undoing = true;
            selected.value = previousMode;
            selected.dispatchEvent(new Event("change", { bubbles: true }));
            undoing = false;
          }, () => selected.focus({ preventScroll: true }));
        }
      } catch (error) {
        uncertain = true;
        policyUncertain = true;
        form.dataset.policyUncertain = "true";
        selected.value = "";
        policyForms.forEach(item => { clearUndo(item.querySelector(".codex-policy-status")); });
        policyStatus(form, "policy-unconfirmed");
        if (error.advice) form.querySelector(".codex-policy-status").textContent = error.advice;
        document.getElementById("policy-uncertain-warning").hidden = false;
        offerReload(form);
      } finally {
        policyPending = false;
        policyForms.forEach(item => { item.querySelector("fieldset").disabled = policyUncertain; });
        selectionChanged();
        form.removeAttribute("aria-busy");
        refreshCommands(form);
        if (!uncertain && hadFocus && (document.activeElement === document.body || document.activeElement === document.documentElement)) selected.focus({ preventScroll: true });
        if (!uncertain && !form.closest("tr")) void refreshDetail();
        resumeNavigation(!uncertain && !syncFailed);
      }
    });
  });
  // 一覧の「状態」列: 公開・非公開のラジオを選んだ時点で保存する。
  // 失敗したら選択を元に戻し、理由を行内に表示する（公開時はサーバーがファイルを再検証する）。
  document.querySelectorAll(".publish-form").forEach(form => {
    const fieldset = form.querySelector("fieldset");
    const status = form.querySelector(".publish-status");
    let saved = [...form.querySelectorAll('input[name="published"]')].find(input => input.defaultChecked)?.value ?? "";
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
        if (typeof result.last_error === "string") showSyncError(result.last_error);
        showStatus(t(result.last_error ? "policy-sync-failed" : "policy-saved"));
        const before = form.querySelector(`input[name="published"][value="${previous}"]`);
        // 読み取れないスキルは公開し直せないため、非公開にした後の「公開」は無効にする。
        const blocked = row?.classList.contains("undeliverable") && value === "false";
        const publish = form.querySelector('input[name="published"][value="true"]');
        const note = form.querySelector(".publish-blocked");
        if (row?.classList.contains("undeliverable")) { publish.disabled = blocked; if (note) note.hidden = !blocked; }
        if (before && !isUndo && !blocked) {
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
        showStatus(t("publish-failed") + " " + failureText(error), true);
      } finally {
        fieldset.disabled = false;
        form.removeAttribute("aria-busy");
        refreshCommands(form);
        if (hadFocus && (document.activeElement === document.body || document.activeElement === document.documentElement)) refocusChecked();
      }
    });
  });
  // fetch の通信失敗（TypeError）はブラウザーの英語の文を出さない。
  function failureText(error) {
    return error instanceof TypeError ? t("server-unreachable") : error.message;
  }
  // 詳細の管理情報: 欄を確定した時点で、本文を残したまま保存する。
  // 欄を無効にすると次の欄へ移れないため、保存中の変更は完了後に続けて送る。
  const metadataForm = document.querySelector("form[data-async-save]");
  if (metadataForm) {
    const fields = Object.fromEntries(["published", "category", "tags"].map(name => [name, metadataForm.querySelector(`input[name="${name}"]`)]));
    const names = Object.keys(fields);
    const status = metadataForm.querySelector(".metadata-status");
    const errorLine = document.getElementById("metadata-error");
    const read = name => name === "published" ? String(fields.published.checked) : fields[name].value;
    const write = (name, value) => {
      if (name === "published") fields.published.checked = value === "true";
      else fields[name].value = value;
    };
    // 確定した値・保存済みの値・直前に拒否された値。
    let saved = Object.fromEntries(names.map(name => [name, name === "published" ? String(fields[name].defaultChecked) : fields[name].defaultValue]));
    const committed = { ...saved };
    // 保存済みの値が別の画面で変わっていたら、手を付けていない欄を合わせる。
    const adopt = latest => {
      names.forEach(name => {
        if (read(name) === saved[name]) write(name, latest[name]);
        if (committed[name] === saved[name]) committed[name] = latest[name];
      });
      saved = latest;
    };
    applyStoredMetadata = page => {
      const form = page.querySelector("form[data-async-save]");
      if (!form || running) return;
      const input = name => form.querySelector(`input[name="${name}"]`);
      adopt({ published: String(input("published").defaultChecked), category: input("category").defaultValue, tags: input("tags").defaultValue });
    };
    const rejected = {};
    // 原因の欄に印を付けられない失敗の理由。続けて送った別の欄が保存できても隠さない。
    let refusal = "";
    // 原因の欄は、サーバーの固定の文と一致するときだけ決める（YAMLのエラーは本文の「tags」などを含むことがある）。
    const blame = { "Too many tags": "tags", "Tag is too long": "tags", "Category is too long": "category" };
    let running = false;
    const changes = () => names.filter(name => committed[name] !== saved[name] && committed[name] !== rejected[name]);
    const mark = (name, invalid) => {
      const input = fields[name];
      if (invalid) {
        input.setAttribute("aria-invalid", "true");
        input.setAttribute("aria-describedby", errorLine.id);
      } else {
        input.removeAttribute("aria-invalid");
        input.removeAttribute("aria-describedby");
        delete rejected[name];
      }
      if (!refusal && !metadataForm.querySelector("[aria-invalid]")) errorLine.hidden = true;
    };
    async function save(isUndo = false) {
      if (running || !changes().length) return;
      running = true;
      metadataPending = true;
      metadataForm.setAttribute("aria-busy", "true");
      clearUndo(status);
      const before = { ...saved };
      const touched = new Set();
      let failed = false;
      let syncFailed = false;
      let pending;
      refusal = "";
      if (!metadataForm.querySelector("[aria-invalid]")) errorLine.hidden = true;
      while ((pending = changes()).length) {
        // 変えた欄だけを送る。ほかの欄は、別の画面で変えた値を上書きしない。
        const sent = Object.fromEntries(pending.map(name => [name, committed[name]]));
        const body = new URLSearchParams({ csrf: metadataForm.querySelector('input[name="csrf"]').value, partial: "true", ...sent });
        status.textContent = t("policy-saving");
        try {
          const response = await fetch(metadataForm.action, { method: "POST", headers: { Accept: "application/json" }, body, keepalive: true });
          let result = {};
          try { result = await response.json(); } catch { /* 下で失敗として扱う。 */ }
          if (!response.ok || typeof result.published !== "boolean" || !Array.isArray(result.tags)) {
            throw Object.assign(new Error(typeof result.error === "string" ? result.error : `HTTP ${response.status}`), { detail: result.detail ?? result.error, refused: true });
          }
          const latest = { published: String(result.published), category: result.category, tags: result.tags.join(", ") };
          // 保存中に打ち足した入力は上書きしない。
          if ("published" in sent) refusal = "";
          pending.forEach(name => {
            if (read(name) === sent[name]) write(name, latest[name]);
            if (committed[name] === sent[name]) committed[name] = latest[name];
            saved[name] = latest[name];
            mark(name, false);
            touched.add(name);
          });
          adopt(latest);
          syncFailed = !!result.last_error;
          showSyncError(result.last_error ?? "");
          status.textContent = refusal && !syncFailed ? "" : t(syncFailed ? "policy-sync-failed" : !result.enabled && !result.search_only ? "policy-disabled" : "policy-saved");
        } catch (error) {
          failed = true;
          status.textContent = "";
          const reason = failureText(error);
          errorLine.textContent = refusal && refusal !== reason ? `${refusal} ${reason}` : reason;
          errorLine.hidden = false;
          // 公開は保存済みの値へ戻し、文字の欄は入力を残して理由を示す。
          const revertPublished = () => {
            write("published", saved.published);
            committed.published = saved.published;
          };
          if (!error.refused) {
            revertPublished();
            break;
          }
          // 原因の欄だけを外し、残りは続けて送る。
          const blamed = pending.filter(name => name === blame[error.detail]);
          if (blamed.length) {
            blamed.forEach(name => {
              rejected[name] = sent[name];
              mark(name, true);
            });
            errorLine.hidden = false;
          } else if (sent.published === "true") {
            // 公開のときの再検証で拒否された。
            refusal = reason;
            revertPublished();
          } else {
            refusal = reason;
            // 原因の欄が分からないときは印を付けず、確定し直すまで送らない。
            pending.forEach(name => {
              if (name === "published") revertPublished();
              else rejected[name] = sent[name];
            });
          }
        }
      }
      running = false;
      metadataPending = false;
      metadataForm.removeAttribute("aria-busy");
      if (touched.size) void refreshDetail();
      if (touched.size && !isUndo) {
        offerUndo(status, () => {
          if (running) return false;
          touched.forEach(name => {
            write(name, before[name]);
            committed[name] = before[name];
          });
          void save(true);
        }, () => fields.published.focus({ preventScroll: true }));
      }
      resumeNavigation(!failed && !syncFailed);
    }
    const commit = () => {
      names.forEach(name => {
        if (name in rejected && !fields[name].hasAttribute("aria-invalid")) delete rejected[name];
        committed[name] = read(name);
        if (name in rejected && committed[name] !== rejected[name]) mark(name, false);
      });
      void save();
    };
    metadataForm.addEventListener("change", event => {
      const name = event.target.name;
      if (!names.includes(name)) return;
      committed[name] = read(name);
      if (name in rejected && committed[name] !== rejected[name]) mark(name, false);
      void save();
    });
    metadataForm.addEventListener("keydown", event => {
      if (event.key !== "Enter" || isComposing(event) || event.target.type === "checkbox" || !(event.target instanceof HTMLInputElement)) return;
      event.preventDefault();
      commit();
    });
    metadataForm.addEventListener("submit", event => {
      event.preventDefault();
      event.stopPropagation();
      commit();
    });
  }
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
              headers: { Accept: "application/json" },
              body: new URLSearchParams(new FormData(form))
            });
            if (!response.ok) {
              const failure = await response.json().catch(() => ({}));
              throw Object.assign(new Error("Preview request failed"), { advice: failure.reload === true ? failure.error : "" });
            }
            preview.innerHTML = await response.text();
          } catch (error) {
            preview.textContent = error.advice || t("preview-failed");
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

  // ほかの画面から「ライブラリ」を押したとき、最後に見ていたフォルダー・絞り込み・ページへ戻す。
  // ライブラリの中では `/` のままにして、全体の一覧へ戻る入口を残す。
  // 先頭は上の帯の「ライブラリ」。ほかに詳細・新規の戻る入口とエラー画面の入口がある。
  const libraryLinks = [...document.querySelectorAll("[data-library-link]")];
  const libraryLink = libraryLinks[0];
  const libraryKey = "skilvella.library";
  const libraryView = ["repository_source", "repository", "q", "source", "tag", "category", "status", "policy", "offset"];
  const pickLibraryView = search => {
    const from = new URLSearchParams(search);
    const view = new URLSearchParams();
    // 保存完了などの通知は一度きりなので、一覧の条件だけを残す。
    for (const name of libraryView) if (from.get(name)) view.set(name, from.get(name));
    return view.size ? `/?${view}` : "/";
  };
  // 「戻る」で復元されたページでも、最後に見た一覧に合わせ直す。
  window.addEventListener("pageshow", () => {
    try {
      if (libraryLink?.getAttribute("aria-current") === "page") {
        if (window.location.pathname === "/") sessionStorage.setItem(libraryKey, pickLibraryView(window.location.search));
      } else if (window.location.pathname === "/") {
        // 一覧を開けなかったエラー画面。同じ条件へ戻さず、全体の一覧を開く。
        sessionStorage.removeItem(libraryKey);
        libraryLinks.forEach(link => link.setAttribute("href", "/"));
      } else {
        const href = pickLibraryView(sessionStorage.getItem(libraryKey)?.slice(1) ?? "");
        libraryLinks.forEach(link => link.setAttribute("href", href));
      }
    } catch { /* ストレージを利用できない場合は全体の一覧を開く。 */ }
  });

  // フォルダーのメニューは、外側を押す・外側へフォーカスを移す・Escape で閉じる。開閉そのものは details が担う。
  const folderMenu = document.querySelector("[data-folder-menu]");
  if (folderMenu) {
    const closeOutside = target => { if (target instanceof Node && !folderMenu.contains(target)) folderMenu.open = false; };
    document.addEventListener("pointerdown", event => closeOutside(event.target));
    folderMenu.addEventListener("focusout", event => closeOutside(event.relatedTarget));
    folderMenu.addEventListener("keydown", event => {
      if (event.key !== "Escape" || !folderMenu.open || isComposing(event)) return;
      event.preventDefault();
      folderMenu.open = false;
      folderMenu.querySelector("summary").focus();
    });
    // 「戻る」で復元したページに、開いたままのメニューを残さない。
    window.addEventListener("pagehide", () => { folderMenu.open = false; });
  }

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
        if (result.reload) { if (status) status.textContent = result.error; return; }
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
    const cause = updates.querySelector("[data-update-detail]");
    let busy = false;
    let info = null;
    function updateStatus(key, values = {}, detail = "") {
      status.textContent = t(key, values) + (detail ? " " + detail : "");
      cause.hidden = true;
    }
    // 案内の文に理由の要約を続け、原因の全文は折りたたみに出す。
    function updateFailed(key, error) {
      updateStatus(key, {}, failureText(error));
      if (!error.detail) return;
      cause.querySelector("p").textContent = error.detail;
      cause.open = false;
      cause.hidden = false;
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
        if (typeof result.detail === "string") error.detail = result.detail;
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
        else updateFailed("update-check-failed", error);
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
        let unlockForms = () => {};
        try {
          let confirmed;
          try {
            confirmed = await askConfirmation({ message: t("update-confirm"), title: t("update-title"), action: t("update-title") });
          } finally {
            // 適用と再起動待ちは長いため、確認の占有はダイアログを閉じた時点で解く。二重起動は busy で防ぐ。
            pendingConfirmation = null;
          }
          if (!confirmed) return;
          busy = true;
          checkButton.disabled = true;
          installButton.disabled = true;
          // 設定の保存で画面が移ると、進捗の表示と自動の再読み込みが失われる。
          unlockForms = lockControls(document.querySelectorAll(
            `${saveOnChangeForms} :is(input, select, textarea, button), [data-language-selector], form button:not([type]), form [type=submit]`,
          ));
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
          unlockForms();
          if (error.reload) status.textContent = error.message;
          else updateFailed("update-install-failed", error);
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
  if (document.documentElement.classList.contains("policy-restoring")) void recoverPolicyOperation();
})();
