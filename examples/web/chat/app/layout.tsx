import type { Metadata } from "next";
import { Overpass, Overpass_Mono } from "next/font/google";

import "./globals.css";

const sans = Overpass({ subsets: ["latin"], variable: "--sans" });
const mono = Overpass_Mono({ subsets: ["latin"], variable: "--mono" });

export const metadata: Metadata = { title: "Agenz refund desk" };

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en" className={`${sans.variable} ${mono.variable}`}>
      <body>{children}</body>
    </html>
  );
}
