// Without scripting, the same links jump to a series of captioned screenshots.
const tabList = document.querySelector('.tour-tabs');
const tabs = [...tabList.querySelectorAll('a')];
const panels = tabs.map(tab => document.querySelector(tab.hash));
tabList.setAttribute('role', 'tablist');

// A native menu keeps all views reachable in one row on small screens.
const menu = document.createElement('select');
menu.className = 'tour-select';
menu.setAttribute('aria-label', 'Features');
for (const tab of tabs) menu.add(new Option(tab.textContent));
menu.addEventListener('change', () => selectView(menu.selectedIndex));
tabList.after(menu);

function selectView(index) {
  menu.selectedIndex = index;
  tabs.forEach((tab, i) => {
    const active = i === index;
    tab.setAttribute('aria-selected', active);
    tab.tabIndex = active ? 0 : -1;
    panels[i].hidden = !active;
  });
}

tabs.forEach((tab, i) => {
  tab.id = panels[i].id + '-tab';
  tab.setAttribute('role', 'tab');
  tab.setAttribute('aria-controls', panels[i].id);
  panels[i].setAttribute('role', 'tabpanel');
  panels[i].setAttribute('aria-labelledby', tab.id);
  tab.addEventListener('click', event => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    selectView(i);
  });
  tab.addEventListener('keydown', event => {
    let index;
    switch (event.key) {
      case 'ArrowLeft': index = (i + tabs.length - 1) % tabs.length; break;
      case 'ArrowRight': index = (i + 1) % tabs.length; break;
      case 'Home': index = 0; break;
      case 'End': index = tabs.length - 1; break;
      case ' ': index = i; break;
      default: return;
    }
    event.preventDefault();
    selectView(index);
    tabs[index].focus();
  });
});

function viewFromHash() {
  const index = tabs.findIndex(tab => tab.hash === location.hash);
  if (index >= 0) selectView(index);
}
selectView(0);
viewFromHash();
window.addEventListener('hashchange', viewFromHash);

// The switch only changes the screenshots. Match the system until it is used.
const appearance = document.querySelector('.appearance');
const system = matchMedia('(prefers-color-scheme: dark)');
function showAppearance(dark) {
  for (const button of appearance.children) {
    button.setAttribute('aria-pressed', button.value === (dark ? 'dark' : 'light'));
  }
  for (const panel of panels) {
    const source = panel.querySelector('source');
    source.media = dark ? 'all' : 'not all';
    panel.querySelector('a').href = dark ? source.srcset : panel.querySelector('img').src;
  }
}
function followSystem() { showAppearance(system.matches); }
followSystem();
system.addEventListener('change', followSystem);
for (const button of appearance.children) {
  button.addEventListener('click', () => {
    system.removeEventListener('change', followSystem);
    showAppearance(button.value === 'dark');
  });
}
appearance.hidden = false;
