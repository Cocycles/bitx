// the global layers first - tokens, element defaults, the legacy classes - so a component's .module.css (bundled in
// import order, after these) wins a tie against them
import './styles/tokens.css';
import './styles/base.css';
import './styles.css';
import './styles/mobile.css';
import { createRoot } from 'react-dom/client';
import { App } from './shell/app';
import { applyTheme } from './shell/theme';

applyTheme();

createRoot(document.getElementById('root')!).render(<App />);
