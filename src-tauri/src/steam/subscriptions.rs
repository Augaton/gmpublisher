use steamworks::{UserList, UserListOrder};

use crate::webview::Addon;

#[tauri::command]
pub fn browse_subscribed_addons(page: u32) -> Result<(u32, Vec<Addon>), String> {
	let (total, items) = steam!().browse_user_addons(UserList::Subscribed, UserListOrder::SubscriptionDateDesc, page)?;
	Ok((total, items.into_iter().map(Addon::from).collect()))
}
