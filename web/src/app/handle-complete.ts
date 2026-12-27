import { Directive, ElementRef, OnDestroy, inject, input } from '@angular/core';
import { Api, Person } from './api';

let nextId = 0;

/**
 * Completes account handles while typing. On a text area it completes the `@name` being
 * typed at the cursor; with `appHandles="whole"` the whole field is one handle.
 * Arrow keys move, Enter or Tab picks, Escape closes.
 */
@Directive({
  selector: '[appHandles]',
  host: {
    '(input)': 'look()',
    '(keydown)': 'key($event)',
    '(blur)': 'close()',
    role: 'combobox',
    'aria-autocomplete': 'list',
    autocomplete: 'off',
  },
})
export class HandleComplete implements OnDestroy {
  readonly appHandles = input<'' | 'whole'>('');
  private readonly api = inject(Api);
  private readonly field: HTMLTextAreaElement | HTMLInputElement = inject(ElementRef).nativeElement;
  private readonly list = document.createElement('ul');
  private found: Person[] = [];
  private at = 0;
  private asked = 0;
  private timer = 0;

  constructor() {
    this.list.className = 'suggest';
    this.list.id = `handles-${nextId++}`;
    this.list.setAttribute('role', 'listbox');
    this.list.hidden = true;
    this.field.setAttribute('aria-controls', this.list.id);
    this.field.setAttribute('aria-expanded', 'false');
  }

  ngOnDestroy(): void {
    clearTimeout(this.timer);
    this.list.remove();
  }

  /** What is being typed: the text of the handle so far, and where it starts. */
  private typed(): { query: string; start: number } | null {
    const upTo = this.field.value.slice(0, this.field.selectionStart ?? this.field.value.length);
    if (this.appHandles() === 'whole') {
      const query = upTo.trim().replace(/^@/, '');
      return query && !/\s/.test(query) ? { query, start: 0 } : null;
    }
    const match = /(^|\s)@([\w.-]+(?:@[\w.-]*)?)$/.exec(upTo);
    return match ? { query: match[2], start: upTo.length - match[2].length - 1 } : null;
  }

  protected look(): void {
    clearTimeout(this.timer);
    const typed = this.typed();
    if (!typed) return this.close();
    const asked = ++this.asked;
    this.timer = window.setTimeout(async () => {
      const found = await this.api.handles(typed.query).catch(() => []);
      // A slower, older answer must not replace a newer one.
      if (asked !== this.asked) return;
      this.found = found.filter((p) => p.acct.includes('@'));
      this.at = 0;
      this.draw();
    }, 120);
  }

  private draw(): void {
    if (!this.found.length) return this.close();
    if (!this.list.isConnected) this.field.after(this.list);
    this.list.replaceChildren(
      ...this.found.map((p, i) => {
        const item = document.createElement('li');
        item.id = `${this.list.id}-${i}`;
        item.setAttribute('role', 'option');
        item.setAttribute('aria-selected', String(i === this.at));
        const name = document.createElement('strong');
        name.textContent = p.name;
        const acct = document.createElement('span');
        acct.className = 'muted';
        acct.textContent = ` @${p.acct}`;
        item.append(name, acct);
        // mousedown, not click: the field must not lose focus first.
        item.addEventListener('mousedown', (e) => {
          e.preventDefault();
          this.pick(i);
        });
        return item;
      }),
    );
    this.list.hidden = false;
    this.field.setAttribute('aria-expanded', 'true');
    this.field.setAttribute('aria-activedescendant', `${this.list.id}-${this.at}`);
  }

  protected close(): void {
    this.asked++;
    this.found = [];
    this.list.hidden = true;
    this.field.setAttribute('aria-expanded', 'false');
    this.field.removeAttribute('aria-activedescendant');
  }

  protected key(event: KeyboardEvent): void {
    if (!this.found.length) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      this.at = (this.at + (event.key === 'ArrowDown' ? 1 : this.found.length - 1)) % this.found.length;
      this.draw();
    } else if (event.key === 'Enter' || event.key === 'Tab') {
      this.pick(this.at);
    } else if (event.key === 'Escape') {
      this.close();
    } else {
      return;
    }
    event.preventDefault();
  }

  private pick(i: number): void {
    const typed = this.typed();
    const person = this.found[i];
    if (!typed || !person) return this.close();
    const whole = this.appHandles() === 'whole';
    const end = this.field.selectionStart ?? this.field.value.length;
    const inserted = whole ? person.acct : `@${person.acct} `;
    this.field.value = whole ? inserted : this.field.value.slice(0, typed.start) + inserted + this.field.value.slice(end);
    const caret = whole ? inserted.length : typed.start + inserted.length;
    this.field.setSelectionRange(caret, caret);
    this.close();
    // Tell the page its field changed, as typing would.
    this.field.dispatchEvent(new Event('input', { bubbles: true }));
  }
}
