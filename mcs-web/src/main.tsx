import React from 'react';
import ReactDOM from 'react-dom/client';
import { LocalLoginGate } from './LocalLoginGate';
import './index.css';
import { installButtonTooltips } from './buttonTooltips';

const removeButtonTooltips = installButtonTooltips(document);
if (import.meta.hot) import.meta.hot.dispose(removeButtonTooltips);

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <LocalLoginGate />
  </React.StrictMode>,
);
