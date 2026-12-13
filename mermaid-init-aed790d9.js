// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

(() => {
    const darkThemes = new Set(['ayu', 'navy', 'coal']);
    const root = document.documentElement;

    const currentMermaidTheme = () => {
        for (const cssClass of root.classList) {
            if (darkThemes.has(cssClass)) {
                return 'dark';
            }
        }
        return 'default';
    };

    let activeTheme = null;
    let renderChain = Promise.resolve();

    // Preserve the raw diagram source before Mermaid replaces it with SVG so theme changes can re-render in place.
    const collectNodes = () => {
        const nodes = Array.from(document.querySelectorAll('.mermaid'));
        for (const node of nodes) {
            if (node.dataset.mermaidSource === undefined) {
                node.dataset.mermaidSource = node.textContent || '';
            }
        }
        return nodes;
    };

    const renderAll = (force) => {
        const targetTheme = currentMermaidTheme();
        if (!force && targetTheme === activeTheme) {
            return;
        }
        activeTheme = targetTheme;

        renderChain = renderChain.then(async () => {
            const nodes = collectNodes();
            if (nodes.length === 0) {
                return;
            }
            for (const node of nodes) {
                node.removeAttribute('data-processed');
                node.textContent = node.dataset.mermaidSource || '';
            }
            mermaid.initialize({ startOnLoad: false, theme: activeTheme });
            await mermaid.run({ nodes });
        }).catch(() => {
            // Keep the page responsive if Mermaid rejects a diagram during rapid theme switches.
        });
    };

    const start = () => {
        renderAll(true);

        // Watch the root class list so theme switches from buttons or shortcuts re-render without reloading.
        const observer = new MutationObserver(() => {
            renderAll(false);
        });
        observer.observe(root, { attributes: true, attributeFilter: ['class'] });
    };

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', start, { once: true });
    } else {
        start();
    }
})();
