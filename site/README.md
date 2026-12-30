# baskrel.com Landing Page

Static developer landing page for **Baskrel** (`https://baskrel.com`). Zero build step, zero framework dependencies.

## Local preview

```sh
python3 -m http.server 4321 --bind 127.0.0.1 --directory site
```

Open `http://127.0.0.1:4321/`.

## Files

- `index.html` — Semantic page structure covering No-Admin MCP, Passkeys-only auth, WooCommerce → Baskrel comparison, AI customization, PostgreSQL transactions, featured crates, and local setup.
- `styles.css` — Responsive design system and interactive component styling.
- `app.js` — Interactive diff switcher, Staff/Shopper MCP simulator, custom store scenario tabs, PostgreSQL rollback demo, crate filter, and clipboard helpers.
