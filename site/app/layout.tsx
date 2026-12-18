import type { Metadata, Viewport } from "next";
import { SITE } from "@/site";
import "./globals.css";

export const metadata: Metadata = {
  metadataBase: new URL(SITE),
  title: "Meet Parachute: a voice that works your Mac",
  description:
    "Parachute is an open-source voice for your Mac. Say what you want done and it does it on your screen, while you watch or keep talking.",
  openGraph: {
    title: "Meet Parachute",
    description: "A voice that works your Mac while you talk to it.",
    type: "article",
    url: "/",
    images: [{ url: "/og.png", width: 2560, height: 1280, alt: "Parachute: near-real-time computer use, by voice" }],
  },
  twitter: { card: "summary_large_image" },
};

export const viewport: Viewport = { themeColor: "#000000", colorScheme: "dark" };

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
