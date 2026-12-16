// The theme switch of the homepage, for the pages that are only text. They read the same without it.
const root = document.documentElement;
const theme = document.querySelector('#theme');
function syncTheme() {
  const dark = root.dataset.palette === 'aurora';
  theme.setAttribute('aria-checked', dark);
  theme.title = dark ? 'Switch to Golden Hour (light)' : 'Switch to Aurora (dark)';
  document.querySelector('meta[name="theme-color"]').content = getComputedStyle(root).getPropertyValue('--sky').trim();
}
syncTheme();
theme.hidden = false;
theme.onclick = () => {
  root.dataset.palette = root.dataset.palette === 'aurora' ? 'golden' : 'aurora';
  syncTheme();
  try { localStorage.setItem('pathweft.palette', root.dataset.palette); } catch { /* Session only. */ }
};
