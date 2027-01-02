// A phone: a narrow touch screen (the Hope app's webview, a mobile browser; never a narrow desktop panel - Hope's own): the layout turns into a bottom tab bar, a
// drawer for the units tree and single-column pages (styles/mobile.css).
import { useEffect, useState } from 'react';

export const PHONE_QUERY = '(max-width: 760px) and (pointer: coarse)';

export function usePhone(): boolean {
  const [phone, setPhone] = useState(() => typeof matchMedia !== 'undefined' && matchMedia(PHONE_QUERY).matches);
  useEffect(() => {
    const m = matchMedia(PHONE_QUERY);
    const on = () => setPhone(m.matches);
    m.addEventListener('change', on);
    return () => m.removeEventListener('change', on);
  }, []);
  return phone;
}
