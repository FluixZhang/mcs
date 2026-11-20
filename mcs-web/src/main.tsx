import React from 'react';
import ReactDOM from 'react-dom/client';
import App from './App.tsx';
import './index.css';
import { installButtonTooltips } from './buttonTooltips';

const removeButtonTooltips = installButtonTooltips(document);
if (import.meta.hot) import.meta.hot.dispose(removeButtonTooltips);

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
