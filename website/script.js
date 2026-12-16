// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
// Add a copy button above each code block. The page works without it.
document.querySelectorAll(".code").forEach(function (box) {
  if (!navigator.clipboard) { return; }
  var button = document.createElement("button");
  button.type = "button";
  button.className = "copy";
  button.textContent = "Copy";
  button.addEventListener("click", function () {
    navigator.clipboard.writeText(box.querySelector("pre").innerText).then(function () {
      button.textContent = "Copied";
      setTimeout(function () { button.textContent = "Copy"; }, 2000);
    });
  });
  var bar = document.createElement("div");
  bar.className = "bar2";
  bar.appendChild(button);
  box.insertBefore(bar, box.firstChild);
});
