"use client";

import { useState } from "react";

export function ShareButton() {
  const [copied, setCopied] = useState(false);
  async function share() {
    const url = location.href.split("#")[0];
    if (navigator.share) {
      try { await navigator.share({ title: "Meet Parachute", url }); } catch { /* dismissed */ }
      return;
    }
    await navigator.clipboard.writeText(url);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }
  return (
    <button type="button" className="chip" onClick={share} aria-live="polite">
      {copied ? "Link copied" : "Share"}
    </button>
  );
}
