import { render } from 'solid-js/web';
import './styles/index.css';
import './styles/selects.css';
import './styles/pages.css';
import './styles/surfaces.css';
import './styles/mobile-shell.css';
import './styles/mobile-dashboard.css';
import './styles/mobile-tasks.css';
import './styles/mobile-task-detail.css';
import './styles/mobile-projects.css';
import './styles/mobile-ops.css';
import './styles/mobile-preview.css';
// App (and its page modules) must be imported AFTER the shared style layers:
// ES module imports run in source order, so importing App first used to put
// every page CSS before base/theme/selects in the bundle.
import App from './App.jsx';

render(() => <App />, document.getElementById('root'));
