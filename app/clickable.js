/** Makes an element that isn't a button work with the keyboard and with screen readers. An icon needs a label. */
export function clickable(node, label) {
	function keydown(e) {
		if (e.target === node && (e.key === 'Enter' || e.key === ' ')) {
			e.preventDefault();
			node.click();
		}
	}
	function update(label) {
		if (label) node.setAttribute('aria-label', label);
	}

	// A row has to stay one
	if (node.tagName !== 'TR' && !node.hasAttribute('role')) node.setAttribute('role', 'button');
	node.tabIndex = 0;
	node.addEventListener('keydown', keydown);
	update(label);

	return { update };
}
