// What the front page tests share: the list of tests, and a few things most of them do.
import { sleep } from "./cdp.mjs";

export const T = [];
/** A test gets the pretend server and a fresh page. `errors: true` when the browser is meant to log some. */
export const t = (name, run, o = {}) => T.push([name, run, o]);

export let U = "";                    // where the page is, known once the server is up
export const setU = (u) => { U = u; };

export const load = async (p) => { await p.go(U); await p.until(() => !document.querySelector("#app").hidden); await sleep(700); };
export const title = () => document.querySelector("#pTitle").textContent;
export const cards = () => [...document.querySelectorAll("#wall .card")].map((c) => c.dataset.k?.split("|")[1] || c.dataset.clip);
export const opened = () => document.querySelector("#player").open;
export const at = () => document.activeElement?.closest?.(".card")?.dataset.k?.split("|")[1];
export const toast = () => { const n = document.querySelector("#toast"); return n.hidden ? "" : n.textContent; };
export const work = () => document.querySelector("#work").textContent;
