import { render } from 'solid-js/web';
import './styles/index.css';
import './styles/selects.css';
import './styles/pages.css';
import './styles/personal.css';
import './styles/surfaces.css';
import './styles/mobile-shell.css';
import './styles/mobile-dashboard.css';
import './styles/mobile-tasks.css';
import './styles/mobile-task-detail.css';
import './styles/mobile-projects.css';
import './styles/mobile-ops.css';
import './styles/mobile-preview.css';
import './styles/sidebar.css';
// App (and its page modules) must be imported AFTER the shared style layers:
// ES module imports run in source order, so importing App first used to put
// every page CSS before base/theme/selects in the bundle.
import App from './App.jsx';

// A long-lived tab can reference lazy-viewer chunks from an older build. The
// build now uses stable lazy-chunk URLs, and this listener is the safety net
// for any remaining mismatch: reload once, then let the user-facing error
// message take over if the resource is genuinely unavailable.
if (typeof window !== 'undefined') {
  window.addEventListener('vite:preloadError', (event) => {
    try {
      const now = Date.now();
      const last = Number(window.sessionStorage.getItem('puck.preloadReloadAt') || 0);
      if (now - last > 15000) {
        window.sessionStorage.setItem('puck.preloadReloadAt', String(now));
        event.preventDefault();
        window.location.reload();
      }
    } catch { /* ignore storage / reload failures */ }
  });
}

render(() => <App />, document.getElementById('root'));
