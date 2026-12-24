/** class names joined, skipping the empty ones: `cx(s.row, active && s.on, 'btn')` */
export const cx = (...names: (string | false | null | undefined)[]) => names.filter(Boolean).join(' ');
