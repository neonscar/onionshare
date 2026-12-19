// Live updates for the chat page; without JavaScript the form and the refresh link still work.
"use strict";
const RETRY_MS = 3000;
const log = document.getElementById("log");
const form = document.getElementById("chat");
let last = Number(log.dataset.last);

function append(nick, text) {
  const item = document.createElement("li");
  const name = document.createElement("b");
  name.textContent = nick;
  item.append(name, ": " + text);
  log.append(item);
  item.scrollIntoView();
}

async function poll() {
  for (;;) {
    try {
      const response = await fetch("messages?wait=1&after=" + last);
      last = Number(response.headers.get("x-chat-last-id")) || last;
      for (const line of (await response.text()).split("\n")) {
        const [id, nick, ...rest] = line.split("\t");
        if (id) append(nick, rest.join("\t"));
      }
    } catch (error) {
      await new Promise((resolve) => setTimeout(resolve, RETRY_MS));
    }
  }
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const text = form.elements.text;
  const body = new URLSearchParams(new FormData(form));
  text.value = "";
  await fetch("send", { method: "POST", body, headers: { Accept: "text/plain" } });
});

poll();
