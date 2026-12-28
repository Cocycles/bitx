// The bitx mark, as on the bitx website: a source unit and the two it reaches.
export function Logo({ size = 26 }: { size?: number }) {
  return (
    <svg viewBox="0 0 32 32" width={size} height={size} aria-hidden="true" className="logo">
      <defs>
        <linearGradient id="bx-src" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" className="logo-src-a" />
          <stop offset="100%" className="logo-src-b" />
        </linearGradient>
      </defs>
      <g stroke="#8b7bff" strokeWidth="2.2" strokeLinecap="round">
        <line x1="12" y1="10" x2="21" y2="12.5" />
        <line x1="10" y1="12.5" x2="11" y2="20.5" />
        <line x1="22" y1="16" x2="15" y2="22" />
      </g>
      <circle cx="9" cy="9" r="4.2" fill="url(#bx-src)" />
      <circle cx="24.5" cy="13.5" r="3.4" fill="#8b7bff" />
      <circle cx="12" cy="24" r="3.4" fill="#8b7bff" />
    </svg>
  );
}
