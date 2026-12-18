/** Parachute's mark: a canopy with a pointer hanging from it. */
export function Mark({ className }: { className?: string }) {
  return (
    <svg className={className} viewBox="0 0 64 64" aria-hidden="true" focusable="false">
      <path d="M6.5 27.5C10 15 20 8.5 32 8.5S54 15 57.5 27.5c.4 1.5-.9 2.8-2.4 2.4C48.7 28.1 41 27 32 27s-16.7 1.1-23.1 2.9c-1.5.4-2.8-.9-2.4-2.4Z" fill="currentColor" />
      <path d="M11 30.5 27.4 41.5M53 30.5 36.6 41.5" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" fill="none" />
      <path d="M27.3 38.6c-.6-1.8 1.1-3.5 2.9-2.9l14.6 5c2 .7 2 3.5 0 4.2l-5.4 1.9a2.6 2.6 0 0 0-1.6 1.6l-1.9 5.4c-.7 2-3.5 2-4.2 0l-4.4-15.2Z" fill="currentColor" />
    </svg>
  );
}

/** A mouse pointer with its tip at the origin. */
export function Pointer() {
  return <path d="M-.7 1.6c-.6-1.8 1.1-3.5 2.9-2.9l14.6 5c2 .7 2 3.5 0 4.2l-5.4 1.9a2.6 2.6 0 0 0-1.6 1.6l-1.9 5.4c-.7 2-3.5 2-4.2 0L-.7 1.6Z" />;
}
