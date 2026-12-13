"use strict";
(() => {
  // CSSを読み込む前に保存済みの選択を適用する。自動追従はCSSのメディアクエリに任せる。
  const key = "skilvella.theme";
  const valid = value => ["auto", "light", "dark"].includes(value) ? value : "auto";
  let preference = "auto";
  const restore = () => { try { preference = valid(localStorage.getItem(key)); } catch {} };

  // ページの配色、ヘッダーのボタン、設定画面の選択欄を同じ値にそろえる。
  const reflect = () => {
    document.documentElement.dataset.theme = preference;
    for (const button of document.querySelectorAll("[data-theme-value]")) {
      button.setAttribute("aria-pressed", String(button.dataset.themeValue === preference));
    }
    const selector = document.querySelector("[data-theme-selector]");
    if (selector) selector.value = preference;
  };
  const choose = value => {
    preference = valid(value);
    reflect();
    try { localStorage.setItem(key, preference); } catch {}
  };

  restore();
  reflect();

  document.addEventListener("DOMContentLoaded", () => {
    reflect();
    for (const button of document.querySelectorAll("[data-theme-value]")) {
      button.addEventListener("click", () => choose(button.dataset.themeValue));
    }
    const selector = document.querySelector("[data-theme-selector]");
    if (!selector) return;
    selector.disabled = false;
    selector.addEventListener("change", () => choose(selector.value));
  });

  // 戻る・進むでは、ブラウザーが選択欄やページを以前の状態に戻すため、その後で保存値にそろえ直す。
  window.addEventListener("pageshow", () => {
    restore();
    reflect();
  });
})();
