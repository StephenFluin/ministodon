import { Directive, output, signal } from '@angular/core';

/** What the server accepts as an attachment. */
export const MEDIA_TYPES = 'image/jpeg,image/png,image/gif,image/webp,image/avif,video/mp4';

const carriesFiles = (event: DragEvent) => !!event.dataTransfer?.types.includes('Files');

/** Lets files be dropped anywhere on the element. Dragged text is left to the browser. */
@Directive({
  selector: '[appDropFiles]',
  host: {
    '[class.dropping]': 'over()',
    '(dragover)': 'drag($event)',
    '(dragleave)': 'leave($event)',
    '(drop)': 'drop($event)',
    '(document:dragover)': 'guard($event)',
    '(document:drop)': 'guard($event)',
  },
})
export class DropFiles {
  readonly appDropFiles = output<File[]>();
  protected readonly over = signal(false);

  protected drag(event: DragEvent): void {
    if (!carriesFiles(event)) return;
    event.preventDefault();
    this.over.set(true);
  }

  protected leave(event: DragEvent): void {
    const inside = event.relatedTarget instanceof Node && (event.currentTarget as Node).contains(event.relatedTarget);
    if (!inside) this.over.set(false);
  }

  protected drop(event: DragEvent): void {
    this.over.set(false);
    if (!carriesFiles(event)) return;
    event.preventDefault();
    this.appDropFiles.emit([...event.dataTransfer!.files]);
  }

  /** A near miss would otherwise open the file in place of the page and lose the draft. */
  protected guard(event: DragEvent): void {
    if (carriesFiles(event)) event.preventDefault();
  }
}
