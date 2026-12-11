/**
 * Opens an HTML dialog as a modal top-layer surface and restores focus on unmount.
 */
export function modalDialog(initialFocus?: () => HTMLElement | null | undefined) {
	return (dialog: HTMLDialogElement) => {
		const previous = document.activeElement;
		if (!dialog.open) dialog.showModal();
		queueMicrotask(() => {
			initialFocus?.()?.focus();
		});
		return () => {
			if (dialog.open) dialog.close();
			queueMicrotask(() => {
				if (previous instanceof HTMLElement && previous.isConnected) {
					previous.focus({ preventScroll: true });
				}
			});
		};
	};
}
