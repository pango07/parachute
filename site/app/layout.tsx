import type { Metadata, Viewport } from "next";
import "./globals.css";

export const metadata: Metadata = {
  title: "Meet Parachute: a voice that works your Mac",
  description:
    "Parachute is an open-source voice for your Mac. Say what you want done and it does it on your screen, while you watch or keep talking.",
  openGraph: {
    title: "Meet Parachute",
    description: "A voice that works your Mac while you talk to it.",
    type: "article",
  },
};

export const viewport: Viewport = {
  themeColor: [
    { media: "(prefers-color-scheme: light)", color: "#ffffff" },
    { media: "(prefers-color-scheme: dark)", color: "#14161f" },
  ],
};

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
