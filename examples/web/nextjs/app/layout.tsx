import type { Metadata } from "next";

export const metadata: Metadata = {
  title: "Agenz refund desk",
  description: "Agenz's Node binding running in a worker process behind Next.js",
};

export default function RootLayout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en">
      <body style={{ fontFamily: "system-ui, sans-serif", maxWidth: 640, margin: "2rem auto", padding: "0 1rem" }}>
        {children}
      </body>
    </html>
  );
}
