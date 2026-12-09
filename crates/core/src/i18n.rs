//! Traductions de l'interface : français (langue d'origine du code), anglais,
//! espagnol et chinois simplifié.
//!
//! Les textes sont écrits en français dans le code ; chaque langue est cherchée
//! dans la table [`STRINGS`] au moment de l'affichage :
//! - [`tr`] : texte fixe ;
//! - [`trf`] : texte à trous (`{}` dans l'ordre, ou `{0}`, `{1}`… quand une langue
//!   change l'ordre des mots) ;
//! - [`text`] : texte déjà composé par le cœur (messages, états des transferts,
//!   historique) : il est reconnu d'après les modèles à trous de la table. Le cœur
//!   et l'historique gardent ainsi leurs textes en français (certains sont
//!   relus : « Refusé… », « Échec… »), et tout se traduit à l'écran, même les
//!   anciens transferts.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Langue de l'interface.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum Lang {
    #[default]
    Fr,
    En,
    Es,
    Zh,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Fr, Lang::En, Lang::Es, Lang::Zh];

    /// Nom de la langue dans cette langue (pour le choix dans les paramètres).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Fr => "Français",
            Lang::En => "English",
            Lang::Es => "Español",
            Lang::Zh => "中文（简体）",
        }
    }

    fn idx(self) -> usize {
        self as usize
    }

    /// Langue de Windows d'après son code (identifiant principal LANGID).
    pub fn from_primary_langid(id: u16) -> Lang {
        match id & 0x3ff {
            0x0c => Lang::Fr,
            0x0a => Lang::Es,
            0x04 => Lang::Zh,
            _ => Lang::En,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Langue affichée à partir de maintenant.
pub fn set(l: Lang) {
    CURRENT.store(l as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    Lang::ALL[(CURRENT.load(Ordering::Relaxed) as usize).min(3)]
}

/// Texte fixe dans la langue choisie (le français tel quel s'il n'est pas dans la table).
pub fn tr(fr: &str) -> &str {
    let l = current();
    if l == Lang::Fr {
        return fr;
    }
    tables().exact.get(fr).map_or(fr, |e| e[l.idx()])
}

/// Texte à trous dans la langue choisie.
pub fn trf(fr: &str, args: &[&dyn Display]) -> String {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    fill(tr(fr), &args)
}

/// Texte composé par le cœur (ou enregistré dans l'historique), traduit s'il est reconnu.
pub fn text(s: &str) -> Cow<'_, str> {
    let l = current();
    if l == Lang::Fr || s.is_empty() {
        return Cow::Borrowed(s);
    }
    translate(s, l, 0)
}

fn translate(s: &str, l: Lang, depth: u8) -> Cow<'_, str> {
    let t = tables();
    if let Some(e) = t.exact.get(s) {
        return Cow::Borrowed(e[l.idx()]);
    }
    if depth >= 3 {
        return Cow::Borrowed(s);
    }
    for (pieces, e) in &t.templates {
        if let Some(caps) = capture(s, pieces) {
            // Les trous peuvent eux-mêmes être des textes connus (« Échec : <erreur> »)
            let args: Vec<String> = caps.iter().map(|c| translate(c, l, depth + 1).into_owned()).collect();
            return Cow::Owned(fill(e[l.idx()], &args));
        }
    }
    Cow::Borrowed(s)
}

/// Morceaux de `s` aux places des trous du modèle (découpé en `pieces`).
fn capture<'a>(s: &'a str, pieces: &[&str]) -> Option<Vec<&'a str>> {
    let mut rest = s.strip_prefix(pieces[0])?;
    let mut caps = Vec::with_capacity(pieces.len() - 1);
    let n = pieces.len() - 1;
    for (i, p) in pieces[1..].iter().enumerate() {
        if i + 1 == n {
            let c = if p.is_empty() { rest } else { rest.strip_suffix(p)? };
            caps.push(c);
            rest = "";
        } else {
            let pos = rest.find(p)?;
            caps.push(&rest[..pos]);
            rest = &rest[pos + p.len()..];
        }
    }
    (rest.is_empty() && caps.iter().all(|c| !c.is_empty())).then_some(caps)
}

/// Remplit les trous `{}` (dans l'ordre) et `{0}`, `{1}`… (par position).
fn fill(t: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(t.len() + 16);
    let mut next = 0;
    let mut rest = t;
    while let Some(pos) = rest.find('{') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(end) = after.find('}') {
            let inner = &after[..end];
            if inner.is_empty() {
                out.push_str(args.get(next).map_or("", String::as_str));
                next += 1;
                rest = &after[end + 1..];
                continue;
            }
            if let Ok(k) = inner.parse::<usize>() {
                out.push_str(args.get(k).map_or("", String::as_str));
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

type Entry = [&'static str; 4];

struct Tables {
    exact: HashMap<&'static str, &'static Entry>,
    /// Modèles à trous, les plus précis (le plus de texte fixe) d'abord
    templates: Vec<(Vec<&'static str>, &'static Entry)>,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut exact = HashMap::new();
        let mut templates = Vec::new();
        for e in STRINGS {
            exact.insert(e[0], e);
            if e[0].contains("{}") {
                templates.push((e[0].split("{}").collect::<Vec<_>>(), e));
            }
        }
        templates.sort_by_key(|(p, _): &(Vec<&str>, &Entry)| std::cmp::Reverse(p.iter().map(|x| x.len()).sum::<usize>()));
        Tables { exact, templates }
    })
}

/// Français, anglais, espagnol, chinois simplifié.
#[rustfmt::skip]
static STRINGS: &[Entry] = &[
    // ---------------------------------------------------------------- Connexion
    ["Créez votre compte", "Create your account", "Crea tu cuenta", "创建你的账户"],
    ["Votre nom", "Your name", "Tu nombre", "你的名字"],
    ["Le nom que verront vos amis", "The name your friends will see", "El nombre que verán tus amigos", "好友会看到的名字"],
    ["Mot de passe (8 caractères min.)", "Password (min. 8 characters)", "Contraseña (mín. 8 caracteres)", "密码（至少 8 个字符）"],
    ["Mot de passe", "Password", "Contraseña", "密码"],
    ["Confirmer le mot de passe", "Confirm password", "Confirmar contraseña", "确认密码"],
    ["Rester connecté", "Stay signed in", "Mantener la sesión iniciada", "保持登录"],
    ["30 jours sur ce PC, même après avoir fermé l'application", "For 30 days on this PC, even after closing the app", "Durante 30 días en este PC, incluso después de cerrar la aplicación", "在此电脑上保持 30 天，关闭应用后依然有效"],
    ["Vérification…", "Verifying…", "Verificando…", "正在验证…"],
    ["Créer mon compte", "Create my account", "Crear mi cuenta", "创建我的账户"],
    ["Se connecter", "Sign in", "Iniciar sesión", "登录"],
    ["Nom : 2 à 32 caractères", "Name: 2 to 32 characters", "Nombre: de 2 a 32 caracteres", "名字：2 到 32 个字符"],
    ["Mot de passe trop court : 8 caractères minimum", "Password too short: 8 characters minimum", "Contraseña demasiado corta: mínimo 8 caracteres", "密码太短：至少 8 个字符"],
    ["Les mots de passe ne correspondent pas", "Passwords don't match", "Las contraseñas no coinciden", "两次输入的密码不一致"],
    ["Notez-le : il ne peut pas être récupéré.", "Write it down: it can't be recovered.", "Anótala: no se puede recuperar.", "请记下密码：它无法找回。"],
    ["SendDirect est déjà ouvert. Retrouvez-le dans la barre des tâches.", "SendDirect is already open. You'll find it in the taskbar.", "SendDirect ya está abierto. Lo encontrarás en la barra de tareas.", "SendDirect 已经打开，请在任务栏中找到它。"],

    // ---------------------------------------------------------------- Barre du haut, statut
    ["Paramètres", "Settings", "Configuración", "设置"],
    ["Historique", "History", "Historial", "历史记录"],
    ["Amis", "Friends", "Amigos", "好友"],
    ["Amis · nouvelles demandes", "Friends · new requests", "Amigos · nuevas solicitudes", "好友 · 新请求"],
    ["Réseau prêt", "Network ready", "Red lista", "网络已就绪"],
    ["Connexion…", "Connecting…", "Conectando…", "正在连接…"],
    ["Hors ligne", "Offline", "Desconectado", "离线"],
    ["En ligne", "Online", "En línea", "在线"],
    ["Absent", "Away", "Ausente", "离开"],
    ["Ne pas déranger", "Do not disturb", "No molestar", "请勿打扰"],
    ["Invisible", "Invisible", "Invisible", "隐身"],
    ["Pas devant l'écran", "Away from the screen", "Lejos de la pantalla", "暂时不在电脑前"],
    ["Aucune notification", "No notifications", "Sin notificaciones", "不显示通知"],
    ["Vos amis vous voient hors ligne", "Friends see you as offline", "Tus amigos te ven desconectado", "好友会看到你处于离线状态"],
    ["Statut", "Status", "Estado", "状态"],
    ["Changer de statut", "Change status", "Cambiar estado", "更改状态"],
    ["Réseau : {}", "Network: {}", "Red: {}", "网络：{}"],

    // ---------------------------------------------------------------- Écran principal
    ["Bienvenue, {}", "Welcome, {}", "¡Hola, {}!", "欢迎，{}"],
    ["Ajoutez un ami pour commencer.", "Add a friend to get started.", "Añade un amigo para empezar.", "添加好友即可开始。"],
    ["Ajouter un ami", "Add a friend", "Añadir un amigo", "添加好友"],
    ["Envoyer à", "Send to", "Enviar a", "发送给"],
    ["Hors ligne : l'envoi partira dès son retour.", "Offline: it will be sent as soon as they're back.", "Desconectado: se enviará en cuanto vuelva.", "对方离线：对方上线后会立即发送。"],
    ["ou cliquez pour les choisir", "or click to choose them", "o haz clic para elegirlos", "或点击选择"],
    ["Activité", "Activity", "Actividad", "传输动态"],
    ["Effacer les terminés", "Clear finished", "Borrar los terminados", "清除已完成"],
    ["dossier · {} fichier · {}", "folder · {} file · {}", "carpeta · {} archivo · {}", "文件夹 · {} 个文件 · {}"],
    ["dossier · {} fichiers · {}", "folder · {} files · {}", "carpeta · {} archivos · {}", "文件夹 · {} 个文件 · {}"],
    ["à {}", "to {}", "para {}", "发给 {}"],
    ["de {}", "from {}", "de {}", "来自 {}"],
    ["Accepter", "Accept", "Aceptar", "接受"],
    ["Refuser", "Decline", "Rechazar", "拒绝"],
    ["Annuler", "Cancel", "Cancelar", "取消"],
    ["Reprendre", "Resume", "Reanudar", "继续"],
    ["Pause", "Pause", "Pausar", "暂停"],
    ["« {} » n'est plus à cet endroit (déplacé ou supprimé)", "“{}” is no longer there (moved or deleted)", "«{}» ya no está ahí (movido o eliminado)", "“{}”已不在原位置（已移动或删除）"],
    ["Dans le dossier", "Show in folder", "Mostrar en carpeta", "在文件夹中显示"],
    ["Ouvrir", "Open", "Abrir", "打开"],
    ["{}/s · reste {}", "{}/s · {} left", "{}/s · quedan {}", "{}/秒 · 剩余 {}"],
    ["Fermer (Échap)", "Close (Esc)", "Cerrar (Esc)", "关闭 (Esc)"],
    ["Demandes · {}", "Requests · {}", "Solicitudes · {}", "好友请求 · {}"],
    ["Empreinte : {}", "Fingerprint: {}", "Huella: {}", "指纹：{}"],
    ["Nom proche de : {}. Vérifiez que c'est bien une nouvelle personne (demandez-lui de vive voix) avant d'accepter.", "Name similar to: {}. Make sure this really is a new person (ask them in person) before accepting.", "Nombre parecido a: {}. Comprueba que es realmente una persona nueva (pregúntale en persona) antes de aceptar.", "名字与 {} 相似。接受前请确认这确实是新的联系人（当面问问对方）。"],
    ["Pas encore d'amis. Ajoutez-en un avec son lien, ou envoyez-lui le vôtre.", "No friends yet. Add one with their link, or send them yours.", "Aún no tienes amigos. Añade uno con su enlace o envíale el tuyo.", "还没有好友。用对方的链接添加，或把你的链接发给对方。"],
    ["Demandes envoyées", "Sent requests", "Solicitudes enviadas", "已发送的请求"],
    ["attend sa réponse", "awaiting reply", "esperando respuesta", "等待对方回复"],
    ["pas encore arrivée", "not delivered yet", "aún no entregada", "尚未送达"],
    ["Retirer", "Withdraw", "Retirar", "撤回"],
    ["Lien de votre ami", "Your friend's link", "Enlace de tu amigo", "好友的链接"],
    ["Ajouter", "Add", "Añadir", "添加"],
    ["Créer mon lien d'ami", "Create my friend link", "Crear mi enlace de amigo", "创建我的好友链接"],
    ["Copier mon lien d'ami", "Copy my friend link", "Copiar mi enlace de amigo", "复制我的好友链接"],
    ["Valable encore {}", "Valid for another {}", "Válido durante {} más", "还剩 {} 有效"],
    ["Lien d'ami copié", "Friend link copied", "Enlace de amigo copiado", "好友链接已复制"],
    ["Valable {}", "Valid for {}", "Válido durante {}", "有效期 {}"],
    ["Désactiver", "Deactivate", "Desactivar", "停用"],
    ["Votre lien ne fonctionnera plus", "Your link will stop working", "Tu enlace dejará de funcionar", "你的链接将失效"],
    ["Nom proche de : {}. Le début de l'empreinte les distingue ; vous pouvez le renommer (•••).", "Name similar to: {}. The start of the fingerprint tells them apart; you can rename them (•••).", "Nombre parecido a: {}. El inicio de la huella los distingue; puedes cambiarle el nombre (•••).", "名字与 {} 相似。可通过指纹开头区分，你也可以给对方改名 (•••)。"],
    ["Options", "Options", "Opciones", "选项"],
    ["Renommer…", "Rename…", "Cambiar nombre…", "重命名…"],
    ["Numéro de sécurité…", "Safety number…", "Número de seguridad…", "安全码…"],
    ["Renommer {}", "Rename {}", "Cambiar el nombre de {}", "重命名 {}"],
    ["Visible seulement chez vous. Laissez vide pour reprendre son nom : {}", "Only you can see it. Leave empty to go back to their own name: {}", "Solo lo ves tú. Déjalo vacío para volver a su nombre: {}", "仅你可见。留空则恢复其本名：{}"],
    ["Supprimer {} de vos amis ?", "Remove {} from your friends?", "¿Eliminar a {} de tus amigos?", "要将 {} 从好友中删除吗？"],
    ["Vous ne pourrez plus vous envoyer de fichiers ni de messages, et les transferts en cours avec cette personne seront annulés. Pour vous retrouver, il faudra vous réinviter.", "You will no longer be able to send each other files or messages, and ongoing transfers with this person will be cancelled. To reconnect, you will need to invite each other again.", "Ya no podréis enviaros archivos ni mensajes, y las transferencias en curso con esta persona se cancelarán. Para volver a conectaros, tendréis que invitaros de nuevo.", "你们将无法再互相发送文件或消息，与此人正在进行的传输也会被取消。如需重新联系，需要再次互相邀请。"],
    ["Supprimer", "Remove", "Eliminar", "删除"],
    ["Clé vérifiée", "Verified key", "Clave verificada", "密钥已验证"],
    ["Clé non vérifiée", "Unverified key", "Clave no verificada", "密钥未验证"],
    ["Nom affiché", "Display name", "Nombre visible", "显示名称"],
    ["Renommer", "Rename", "Cambiar nombre", "重命名"],
    ["Son nom : {}", "Their name: {}", "Su nombre: {}", "对方的名字：{}"],
    ["⚠ Nom proche de : {}", "⚠ Name similar to: {}", "⚠ Nombre parecido a: {}", "⚠ 名字与 {} 相似"],
    ["Numéro de sécurité", "Safety number", "Número de seguridad", "安全码"],
    ["Empreinte de sa clé : {}", "Their key fingerprint: {}", "Huella de su clave: {}", "对方密钥指纹：{}"],
    ["Le même chez vous deux : comparez-le de vive voix.", "It's the same on both your devices: compare it in person.", "Es el mismo en los dos dispositivos: compáralo en persona.", "你们双方的安全码相同：请当面核对。"],
    ["Les numéros correspondent", "The numbers match", "Los números coinciden", "安全码一致"],
    ["Supprimer des amis", "Remove friend", "Eliminar de amigos", "删除好友"],
    ["Où placer le dossier « {} » ?", "Where should the “{}” folder go?", "¿Dónde guardar la carpeta «{}»?", "将文件夹“{}”保存到哪里？"],
    ["Enregistrer « {} »", "Save “{}”", "Guardar «{}»", "保存“{}”"],

    // ---------------------------------------------------------------- Historique
    ["Rechercher un nom ou un ami", "Search by file name or friend", "Buscar por nombre o amigo", "按文件名或好友搜索"],
    ["Confirmer : effacer les {}", "Confirm: clear all {}", "Confirmar: borrar los {}", "确认：清除全部 {} 条"],
    ["Tout effacer", "Clear all", "Borrar todo", "全部清除"],
    ["Aucun transfert pour l'instant.", "No transfers yet.", "Aún no hay transferencias.", "暂无传输记录。"],
    ["Aucun résultat.", "No results.", "Sin resultados.", "无结果。"],
    ["terminé", "completed", "completado", "已完成"],
    ["déplacé ou supprimé", "moved or deleted", "movido o eliminado", "已移动或删除"],
    ["aujourd'hui {}", "today {}", "hoy {}", "今天 {}"],
    ["hier {}", "yesterday {}", "ayer {}", "昨天 {}"],

    // ---------------------------------------------------------------- Paramètres
    ["Général", "General", "General", "常规"],
    ["Apparence", "Appearance", "Apariencia", "外观"],
    ["Compte", "Account", "Cuenta", "账户"],
    ["Fichiers reçus", "Received files", "Archivos recibidos", "接收的文件"],
    ["Dossier de réception", "Download folder", "Carpeta de descargas", "接收文件夹"],
    ["Changer…", "Change…", "Cambiar…", "更改…"],
    ["Choisir l'emplacement à chaque réception", "Choose where to save each time", "Elegir dónde guardar cada vez", "每次接收时选择保存位置"],
    ["Sinon, les fichiers acceptés sont enregistrés directement dans le dossier de réception.", "Otherwise, accepted files are saved straight to the download folder.", "Si no, los archivos aceptados se guardan directamente en la carpeta de descargas.", "否则，接受的文件会直接保存到接收文件夹。"],
    ["Afficher le fichier dans l'Explorateur une fois reçu", "Show the file in File Explorer once received", "Mostrar el archivo en el Explorador al recibirlo", "接收完成后在文件资源管理器中显示"],
    ["Notifications et démarrage", "Notifications and startup", "Notificaciones e inicio", "通知与启动"],
    ["M'avertir des fichiers et demandes d'ami reçus", "Notify me of incoming files and friend requests", "Avisarme de archivos y solicitudes de amistad recibidos", "收到文件和好友请求时通知我"],
    ["Notification Windows, même quand l'application est réduite", "Windows notification, even when the app is minimized", "Notificación de Windows, incluso con la aplicación minimizada", "即使应用已最小化，也会显示 Windows 通知"],
    ["Lancer au démarrage de Windows", "Launch when Windows starts", "Iniciar con Windows", "Windows 启动时自动运行"],
    ["Réglages Windows…", "Windows settings…", "Configuración de Windows…", "Windows 设置…"],
    ["Paramètres › Applications › Démarrage", "Settings › Apps › Startup", "Configuración › Aplicaciones › Inicio", "设置 › 应用 › 启动"],
    ["Liens d'ami", "Friend links", "Enlaces de amigo", "好友链接"],
    ["Durée de validité de mon lien d'ami", "My friend link stays valid for", "Mi enlace de amigo es válido durante", "我的好友链接有效期"],
    [" heures", " hours", " horas", " 小时"],
    ["Langue", "Language", "Idioma", "语言"],
    ["Langue de l'application", "App language", "Idioma de la aplicación", "应用语言"],
    ["Automatique (Windows)", "Automatic (Windows)", "Automático (Windows)", "自动（跟随 Windows）"],
    ["Enregistrer", "Save", "Guardar", "保存"],
    ["Halos", "Halos", "Halos", "光晕"],
    ["Couleur", "Color", "Color", "纯色"],
    ["Clair", "Light", "Claro", "浅色"],
    ["Modifier ce thème", "Edit this theme", "Editar este tema", "编辑此主题"],
    ["Supprimer ce thème", "Delete this theme", "Eliminar este tema", "删除此主题"],
    ["Personnaliser", "Customize", "Personalizar", "自定义"],
    ["Horizon", "Horizon", "Horizonte", "地平线"],
    ["Aurore", "Aurora", "Aurora", "极光"],
    ["Crépuscule", "Twilight", "Crepúsculo", "暮光"],
    ["Abysse", "Abyss", "Abismo", "深渊"],
    ["Sable", "Sand", "Arena", "沙丘"],
    ["Forêt", "Forest", "Bosque", "森林"],
    ["Braise", "Ember", "Brasa", "余烬"],
    ["Constellation", "Constellation", "Constelación", "星座"],
    ["Néon", "Neon", "Neón", "霓虹"],
    ["Lagon", "Lagoon", "Laguna", "泻湖"],
    ["Galaxie", "Galaxy", "Galaxia", "星系"],
    ["Mon compte", "My account", "Mi cuenta", "我的账户"],
    ["Empreinte de votre clé : {}", "Your key fingerprint: {}", "Huella de tu clave: {}", "你的密钥指纹：{}"],
    ["Se déconnecter", "Sign out", "Cerrar sesión", "退出登录"],
    ["Changer le mot de passe", "Change password", "Cambiar contraseña", "更改密码"],
    ["Mot de passe actuel", "Current password", "Contraseña actual", "当前密码"],
    ["Nouveau mot de passe (8 caractères min.)", "New password (min. 8 characters)", "Nueva contraseña (mín. 8 caracteres)", "新密码（至少 8 个字符）"],
    ["Confirmer le nouveau mot de passe", "Confirm new password", "Confirmar nueva contraseña", "确认新密码"],
    ["Application", "App", "Aplicación", "应用"],
    ["Version {}", "Version {}", "Versión {}", "版本 {}"],
    ["· mises à jour par le Microsoft Store", "· updates via the Microsoft Store", "· actualizaciones por Microsoft Store", "· 通过 Microsoft Store 更新"],
    ["recherche…", "checking…", "buscando…", "正在检查…"],
    ["à jour", "up to date", "actualizada", "已是最新版本"],
    ["version {} disponible", "version {} available", "versión {} disponible", "版本 {} 可用"],
    ["vérification impossible : {}", "couldn't check: {}", "no se pudo comprobar: {}", "无法检查：{}"],
    ["Rechercher une mise à jour", "Check for updates", "Buscar actualizaciones", "检查更新"],
    ["Ouvrir le dossier des rapports d'erreur", "Open the error reports folder", "Abrir la carpeta de informes de errores", "打开错误报告文件夹"],
    ["Un problème est survenu lors de la dernière utilisation. Un rapport a été enregistré (Paramètres › Compte).", "A problem occurred the last time the app was used. A report was saved (Settings › Account).", "Hubo un problema la última vez que se usó la aplicación. Se guardó un informe (Configuración › Cuenta).", "上次使用时出现问题，已保存报告（设置 › 账户）。"],

    // ---------------------------------------------------------------- Éditeur de halos
    ["Personnaliser les halos", "Customize halos", "Personalizar halos", "自定义光晕"],
    ["Cliquez sur l'application pour poser un halo. Cliquez sur un halo pour le choisir, faites-le glisser pour le déplacer.", "Click on the app to place a halo. Click a halo to select it, drag it to move it.", "Haz clic en la aplicación para colocar un halo. Haz clic en un halo para seleccionarlo y arrástralo para moverlo.", "点击应用界面即可放置光晕。点击光晕可选中，拖动可移动。"],
    ["Halo choisi", "Selected halo", "Halo seleccionado", "已选光晕"],
    ["Taille", "Size", "Tamaño", "大小"],
    ["Supprimer ce halo", "Delete this halo", "Eliminar este halo", "删除此光晕"],
    ["Aucun halo pour l'instant.", "No halos yet.", "Aún no hay halos.", "暂无光晕。"],
    ["1 halo. Cliquez dessus pour changer sa couleur.", "1 halo. Click it to change its color.", "1 halo. Haz clic en él para cambiar su color.", "1 个光晕。点击它可更改颜色。"],
    ["{} halos. Cliquez sur l'un d'eux pour changer sa couleur.", "{} halos. Click one to change its color.", "{} halos. Haz clic en uno para cambiar su color.", "{} 个光晕。点击任意一个可更改颜色。"],
    ["Thème", "Theme", "Tema", "主题"],
    ["Nom du thème", "Theme name", "Nombre del tema", "主题名称"],
    ["Enregistrer le thème", "Save theme", "Guardar tema", "保存主题"],
    ["Mon thème", "My theme", "Mi tema", "我的主题"],
    ["Mon thème {}", "My theme {}", "Mi tema {}", "我的主题 {}"],

    // ---------------------------------------------------------------- Fermeture, erreur grave
    ["Des transferts sont en cours", "Transfers are in progress", "Hay transferencias en curso", "有传输正在进行"],
    ["Un transfert est en cours", "A transfer is in progress", "Hay una transferencia en curso", "有一个传输正在进行"],
    ["Fermer l'application coupe les {} transferts en cours : ils reprendront là où ils en étaient, mais seulement quand elle sera rouverte des deux côtés.", "Closing the app stops the {} transfers in progress: they'll resume where they left off, but only once the app is open again on both sides.", "Cerrar la aplicación detiene las {} transferencias en curso: se reanudarán donde se quedaron, pero solo cuando vuelva a estar abierta en ambos lados.", "关闭应用会中断正在进行的 {} 个传输：它们会从中断处继续，但需要双方都重新打开应用。"],
    ["Fermer l'application coupe le transfert : il reprendra là où il en était, mais seulement quand elle sera rouverte des deux côtés.", "Closing the app stops the transfer: it'll resume where it left off, but only once the app is open again on both sides.", "Cerrar la aplicación detiene la transferencia: se reanudará donde se quedó, pero solo cuando vuelva a estar abierta en ambos lados.", "关闭应用会中断传输：它会从中断处继续，但需要双方都重新打开应用。"],
    ["Réduire la fenêtre laisse continuer les transferts.", "Minimizing the window lets transfers continue.", "Minimizar la ventana permite que las transferencias continúen.", "最小化窗口可让传输继续进行。"],
    ["Réduire", "Minimize", "Minimizar", "最小化"],
    ["Rester", "Keep open", "Mantener abierta", "保持打开"],
    ["Fermer quand même", "Close anyway", "Cerrar de todos modos", "仍然关闭"],
    ["Un problème est survenu", "Something went wrong", "Se produjo un problema", "出现问题"],
    ["La partie réseau de l'application s'est arrêtée. Redémarrez-la : vos amis et vos transferts en cours sont conservés et reprendront.", "The app's network component stopped. Restart the app: your friends and ongoing transfers are kept and will resume.", "La parte de red de la aplicación se detuvo. Reiníciala: tus amigos y transferencias en curso se conservan y se reanudarán.", "应用的网络组件已停止。请重新启动应用：你的好友和进行中的传输都会保留并继续。"],
    ["Détail : {}", "Details: {}", "Detalle: {}", "详情：{}"],
    ["Redémarrer", "Restart", "Reiniciar", "重新启动"],
    ["Voir le rapport", "View report", "Ver informe", "查看报告"],
    ["Ouvrir un programme ?", "Open a program?", "¿Abrir un programa?", "要打开程序吗？"],
    ["« {} » est un programme ou un script envoyé par {}.\n\nNe l'ouvrez que si vous l'attendiez et que vous avez confiance : un programme peut prendre le contrôle de votre PC.", "“{}” is a program or script sent by {}.\n\nOnly open it if you were expecting it and trust the sender: a program can take control of your PC.", "«{}» es un programa o script enviado por {}.\n\nÁbrelo solo si lo esperabas y confías en quien lo envía: un programa puede tomar el control de tu PC.", "“{}”是 {} 发送的程序或脚本。\n\n只有在你预期收到并且信任对方时才打开：程序可能会控制你的电脑。"],

    // ---------------------------------------------------------------- Mises à jour
    ["Les transferts en cours reprendront tout seuls après le redémarrage", "Ongoing transfers will resume automatically after the restart", "Las transferencias en curso se reanudarán solas tras el reinicio", "重启后，进行中的传输会自动继续"],
    ["Vous avez la version {}", "You have version {}", "Tienes la versión {}", "当前版本 {}"],
    ["Nouvelle version {} disponible", "New version {} available", "Nueva versión {} disponible", "新版本 {} 可用"],
    ["Téléchargement de la version {}…", "Downloading version {}…", "Descargando la versión {}…", "正在下载版本 {}…"],
    ["Mise à jour installée : redémarrage…", "Update installed: restarting…", "Actualización instalada: reiniciando…", "更新已安装：正在重启…"],
    ["La mise à jour n'a pas pu s'installer", "The update couldn't be installed", "No se pudo instalar la actualización", "更新无法安装"],
    ["Mettre à jour", "Update", "Actualizar", "更新"],
    ["Plus tard", "Later", "Más tarde", "稍后"],
    ["Page de téléchargement", "Download page", "Página de descarga", "下载页面"],
    ["Nouveautés", "What's new", "Novedades", "新功能"],
    ["GitHub a répondu {}", "GitHub replied {}", "GitHub respondió {}", "GitHub 返回 {}"],
    ["réponse de GitHub inattendue", "unexpected response from GitHub", "respuesta inesperada de GitHub", "GitHub 返回了意外的响应"],
    ["impossible de remplacer l'application : {}", "couldn't replace the app: {}", "no se pudo reemplazar la aplicación: {}", "无法替换应用：{}"],
    ["impossible d'installer la nouvelle version : {}", "couldn't install the new version: {}", "no se pudo instalar la nueva versión: {}", "无法安装新版本：{}"],
    ["empreinte du fichier incorrecte : téléchargement abîmé ou modifié", "wrong file checksum: download damaged or modified", "huella del archivo incorrecta: descarga dañada o modificada", "文件校验值不正确：下载已损坏或被修改"],
    ["le fichier téléchargé n'est pas un programme Windows", "the downloaded file isn't a Windows program", "el archivo descargado no es un programa de Windows", "下载的文件不是 Windows 程序"],
    ["téléchargement incomplet ({} octets sur {})", "incomplete download ({} of {} bytes)", "descarga incompleta ({} de {} bytes)", "下载不完整（{} / {} 字节）"],
    ["registre inaccessible (erreur {})", "registry unavailable (error {})", "registro inaccesible (error {})", "无法访问注册表（错误 {}）"],
    ["lancement au démarrage non modifié (erreur {})", "startup launch not changed (error {})", "inicio con Windows no modificado (error {})", "未能更改开机启动设置（错误 {}）"],

    // ---------------------------------------------------------------- États des transferts (interface)
    ["en attente de son accord", "waiting for their approval", "esperando su aprobación", "等待对方同意"],
    ["veut vous l'envoyer", "wants to send you this", "quiere enviártelo", "想发送给你"],
    ["connexion…", "connecting…", "conectando…", "正在连接…"],
    ["coupé, reprise automatique", "interrupted, resumes automatically", "interrumpido, se reanudará solo", "已中断，将自动继续"],
    ["en pause", "paused", "en pausa", "已暂停"],
    ["mis en pause par {}", "paused by {}", "pausado por {}", "已被 {} 暂停"],
    ["terminé, vérifié", "completed, verified", "completado, verificado", "已完成并验证"],
    ["reçu et vérifié", "received and verified", "recibido y verificado", "对方已接收并验证"],
    ["refusé", "declined", "rechazado", "已拒绝"],
    ["annulé", "cancelled", "cancelado", "已取消"],
    ["échec", "failed", "error", "失败"],
    ["échec : {}", "failed: {}", "error: {}", "失败：{}"],
    ["choisir un ami", "choose a friend", "elige un amigo", "选择好友"],

    // ---------------------------------------------------------------- Messages du cœur
    ["erreur interne", "internal error", "error interno", "内部错误"],
    ["erreur interne ({})", "internal error ({})", "error interno ({})", "内部错误（{}）"],
    ["tâche interrompue", "task interrupted", "tarea interrumpida", "任务已中断"],
    ["Non connecté", "Not connected", "No conectado", "未连接"],
    ["démarrage du réseau impossible : {}", "couldn't start the network: {}", "no se pudo iniciar la red: {}", "无法启动网络：{}"],
    ["impossible de démarrer : {}", "couldn't start: {}", "no se pudo iniciar: {}", "无法启动：{}"],
    ["Impossible d'enregistrer : {}", "Couldn't save: {}", "No se pudo guardar: {}", "无法保存：{}"],
    ["un inconnu", "someone unknown", "un desconocido", "陌生人"],
    ["vous", "you", "tú", "你"],
    ["un autre ami nommé {}", "another friend named {}", "otro amigo llamado {}", "另一位名叫 {} 的好友"],
    ["En pause", "Paused", "En pausa", "已暂停"],
    ["Mis en pause par {}", "Paused by {}", "Pausado por {}", "已被 {} 暂停"],
    ["Reprendra quand {} sera en ligne", "Will resume when {} is online", "Se reanudará cuando {} esté en línea", "{} 上线后将继续"],
    ["Reprise : en attente de {}", "Resuming: waiting for {}", "Reanudando: esperando a {}", "正在继续：等待 {}"],
    ["Reprise : {} reprend l'envoi", "Resuming: {} is resuming the transfer", "Reanudando: {} reanuda el envío", "正在继续：{} 正在恢复发送"],
    ["Aucun compte sur ce PC : créez-en un.", "No account on this PC: create one.", "No hay ninguna cuenta en este PC: crea una.", "此电脑上没有账户：请创建一个。"],
    ["Nom ou mot de passe incorrect", "Incorrect name or password", "Nombre o contraseña incorrectos", "名字或密码错误"],
    ["compte abîmé", "damaged account", "cuenta dañada", "账户已损坏"],
    ["Ancien mot de passe incorrect", "Incorrect current password", "Contraseña actual incorrecta", "当前密码错误"],
    ["Un compte existe déjà sur ce PC", "An account already exists on this PC", "Ya existe una cuenta en este PC", "此电脑上已有账户"],
    ["Un compte existe déjà sur ce PC : connectez-vous.", "An account already exists on this PC: sign in.", "Ya existe una cuenta en este PC: inicia sesión.", "此电脑上已有账户：请登录。"],
    ["Impossible d'enregistrer le compte : {}", "Couldn't save the account: {}", "No se pudo guardar la cuenta: {}", "无法保存账户：{}"],
    ["Mot de passe changé", "Password changed", "Contraseña cambiada", "密码已更改"],
    ["Mot de passe non changé : {}", "Password not changed: {}", "Contraseña no cambiada: {}", "密码未更改：{}"],
    ["« Rester connecté » indisponible : {}", "“Stay signed in” unavailable: {}", "«Mantener la sesión iniciada» no disponible: {}", "“保持登录”不可用：{}"],
    ["« Rester connecté » n'est disponible que sous Windows", "“Stay signed in” is only available on Windows", "«Mantener la sesión iniciada» solo está disponible en Windows", "“保持登录”仅在 Windows 上可用"],
    ["protection Windows indisponible", "Windows protection unavailable", "protección de Windows no disponible", "Windows 保护不可用"],
    ["non disponible", "unavailable", "no disponible", "不可用"],
    ["Échec : {}", "Failed: {}", "Error: {}", "失败：{}"],
    ["En attente que {} soit en ligne", "Waiting for {} to come online", "Esperando a que {} esté en línea", "等待 {} 上线"],
    ["En attente que {} accepte", "Waiting for {} to accept", "Esperando a que {} acepte", "等待 {} 接受"],
    ["Nom invalide : 2 à 32 caractères", "Invalid name: 2 to 32 characters", "Nombre no válido: de 2 a 32 caracteres", "名字无效：需要 2 到 32 个字符"],
    ["Demande à {} retirée", "Request to {} withdrawn", "Solicitud a {} retirada", "已撤回发给 {} 的请求"],
    ["Tous vos liens d'ami sont désactivés", "All your friend links are deactivated", "Todos tus enlaces de amigo están desactivados", "你的所有好友链接均已停用"],
    ["Refusé", "Declined", "Rechazado", "已拒绝"],
    ["Annulé", "Cancelled", "Cancelado", "已取消"],
    ["Historique non effacé : {}", "History not cleared: {}", "Historial no borrado: {}", "历史记录未清除：{}"],
    ["Paramètres non enregistrés : {}", "Settings not saved: {}", "Configuración no guardada: {}", "设置未保存：{}"],
    ["Connectez-vous d'abord", "Sign in first", "Inicia sesión primero", "请先登录"],
    ["Un lien ne sert qu'à une seule personne", "Each link works for one person only", "Cada enlace sirve para una sola persona", "每个链接仅限一人使用"],
    ["Dès que vous acceptez la demande d'ami, le lien ne fonctionne plus : personne d'autre ne peut s'en servir.", "As soon as you accept the friend request, the link stops working: nobody else can use it.", "En cuanto aceptas la solicitud de amistad, el enlace deja de funcionar: nadie más puede usarlo.", "一旦你接受好友请求，该链接即失效，其他人无法再使用。"],
    ["Votre lien d'ami a servi : il n'est plus valable", "Your friend link has been used: it no longer works", "Tu enlace de amigo ya se ha usado: ya no es válido", "你的好友链接已被使用，现已失效"],
    ["{} vous a envoyé un message", "{} sent you a message", "{} te ha enviado un mensaje", "{} 给你发送了一条消息"],
    ["Ouvrez SendDirect pour le lire.", "Open SendDirect to read it.", "Abre SendDirect para leerlo.", "打开 SendDirect 即可查看。"],
    ["{} est hors ligne : le message partira dès son retour", "{} is offline: the message will go as soon as they're back", "{} no está conectado: el mensaje se enviará en cuanto vuelva", "{} 不在线：消息将在对方上线后发送"],
    ["Hors ligne : {}. L'envoi partira dès leur retour.", "Offline: {}. It will go as soon as they're back.", "Sin conexión: {}. Se enviará en cuanto vuelvan.", "离线：{}。将在对方上线后发送。"],
    ["Titre (facultatif)", "Title (optional)", "Título (opcional)", "标题（可选）"],
    ["Description, lien… (facultatif)", "Description, link… (optional)", "Descripción, enlace… (opcional)", "描述、链接…（可选）"],
    ["Pièces jointes ({})", "Attachments ({})", "Archivos adjuntos ({})", "附件（{}）"],
    ["Pièces jointes", "Attachments", "Archivos adjuntos", "附件"],
    ["Ajouter des fichiers…", "Add files…", "Añadir archivos…", "添加文件…"],
    ["Ajouter un dossier…", "Add a folder…", "Añadir una carpeta…", "添加文件夹…"],
    ["dossier", "folder", "carpeta", "文件夹"],
    ["Envoyer", "Send", "Enviar", "发送"],
    ["Fermer", "Close", "Cerrar", "关闭"],
    ["Message de {}", "Message from {}", "Mensaje de {}", "来自 {} 的消息"],
    ["Message pour {}", "Message to {}", "Mensaje para {}", "发给 {} 的消息"],
    ["Tout accepter ({})", "Accept all ({})", "Aceptar todo ({})", "全部接受（{}）"],
    ["Copier la description", "Copy the description", "Copiar la descripción", "复制描述"],
    ["Glissez vos fichiers ou dossiers ici", "Drag your files or folders here", "Arrastra aquí tus archivos o carpetas", "将文件或文件夹拖到这里"],
    ["Relâchez pour joindre", "Release to attach", "Suelta para adjuntar", "松开即可添加"],
    ["Glissez-en d'autres ici", "Drag more here", "Arrastra más aquí", "可继续拖入更多"],
    ["Ctrl+Entrée pour envoyer", "Ctrl+Enter to send", "Ctrl+Intro para enviar", "按 Ctrl+Enter 发送"],
    ["Pièces jointes pour {}", "Attachments for {}", "Archivos adjuntos para {}", "发给 {} 的附件"],
    ["Ouvrir le lien", "Open the link", "Abrir el enlace", "打开链接"],
    ["Retirer de la liste", "Remove from the list", "Quitar de la lista", "从列表中移除"],
    ["Copier", "Copy", "Copiar", "复制"],
    ["Copié", "Copied", "Copiado", "已复制"],
    ["Choisissez d'abord à qui envoyer le message.", "First choose who to send the message to.", "Primero elige a quién enviar el mensaje.", "请先选择要发送给谁。"],
    ["Retirer des destinataires", "Remove from recipients", "Quitar de los destinatarios", "从收件人中移除"],
    ["Ajouter aux destinataires", "Add to recipients", "Añadir a los destinatarios", "添加为收件人"],
    ["Envoyer avec SendDirect", "Send with SendDirect", "Enviar con SendDirect", "用 SendDirect 发送"],
    ["Envoyer un fichier par clic droit dans l'Explorateur", "Send a file by right-clicking it in File Explorer", "Enviar un archivo con clic derecho en el Explorador", "在文件资源管理器中右键发送文件"],
    ["Ajoute « Envoyer avec SendDirect » quand vous faites un clic droit sur un fichier ou un dossier (Windows 11 : dans « Afficher d'autres options »).", "Adds “Send with SendDirect” when you right-click a file or folder (Windows 11: under “Show more options”).", "Añade «Enviar con SendDirect» al hacer clic derecho en un archivo o carpeta (Windows 11: en «Mostrar más opciones»).", "右键单击文件或文件夹时显示“用 SendDirect 发送”（Windows 11：在“显示更多选项”中）。"],
    ["Absent (PC inutilisé)", "Away (PC idle)", "Ausente (PC inactivo)", "离开（电脑闲置）"],
    ["lien d'ami invalide", "invalid friend link", "enlace de amigo no válido", "好友链接无效"],
    ["ce n'est pas un lien d'ami SendDirect (il commence par {})", "this isn't a SendDirect friend link (it starts with {})", "no es un enlace de amigo de SendDirect (empieza por {})", "这不是 SendDirect 好友链接（应以 {} 开头）"],
    ["C'est votre propre lien : envoyez-le à votre ami", "That's your own link: send it to your friend", "Es tu propio enlace: envíaselo a tu amigo", "这是你自己的链接：请把它发给你的好友"],
    ["{} est déjà votre ami", "{} is already your friend", "{} ya es tu amigo", "{} 已经是你的好友"],
    ["Demande envoyée à {} : en attente de son accord", "Request sent to {}: waiting for their approval", "Solicitud enviada a {}: esperando su aprobación", "已向 {} 发送请求：等待对方同意"],
    ["{} est maintenant votre ami", "{} is now your friend", "{} ahora es tu amigo", "{} 现在是你的好友了"],
    ["votre propre nom", "your own name", "tu propio nombre", "你自己的名字"],
    ["« {} » ressemble trop à {} : choisissez un nom bien différent", "“{}” is too similar to {}: choose a clearly different name", "«{}» se parece demasiado a {}: elige un nombre bien distinto", "“{}”与 {} 太相似：请换一个明显不同的名字"],
    ["Connexion au réseau en cours, réessayez dans un instant", "Connecting to the network, try again in a moment", "Conectando a la red, inténtalo de nuevo en un momento", "正在连接网络，请稍后重试"],
    ["Cet ami n'est plus dans votre liste", "This friend is no longer in your list", "Este amigo ya no está en tu lista", "此好友已不在你的列表中"],
    ["Préparation…", "Preparing…", "Preparando…", "正在准备…"],
    ["Envoi impossible : {}", "Couldn't send: {}", "No se pudo enviar: {}", "无法发送：{}"],
    ["« {} » : {} élément(s) ignoré(s) (raccourcis vers d'autres emplacements, ou dossiers et fichiers inaccessibles)", "“{}”: {} item(s) skipped (shortcuts to other locations, or inaccessible files and folders)", "«{}»: {} elemento(s) omitido(s) (accesos directos a otras ubicaciones, o archivos y carpetas inaccesibles)", "“{}”：已跳过 {} 项（指向其他位置的快捷方式，或无法访问的文件和文件夹）"],
    ["transfert introuvable", "transfer not found", "transferencia no encontrada", "找不到该传输"],
    ["dossier de réception inaccessible : {}", "download folder unavailable: {}", "carpeta de descargas inaccesible: {}", "无法访问接收文件夹：{}"],
    ["Un autre fichier est déjà en cours de réception à cet endroit : choisissez un autre nom", "Another file is already being received at this location: choose another name", "Ya se está recibiendo otro archivo en esta ubicación: elige otro nombre", "该位置已有另一个文件正在接收：请换一个名字"],
    ["Pas assez de place sur le disque pour « {} » ({} nécessaires, {} libres)", "Not enough disk space for “{}” ({} needed, {} free)", "No hay espacio suficiente en el disco para «{}» (se necesitan {}, hay {} libres)", "磁盘空间不足，无法保存“{}”（需要 {}，可用 {}）"],
    ["impossible d'écrire dans le dossier de réception : {}", "couldn't write to the download folder: {}", "no se pudo escribir en la carpeta de descargas: {}", "无法写入接收文件夹：{}"],
    ["Accepté : {} commence l'envoi", "Accepted: {} is starting the transfer", "Aceptado: {} empieza el envío", "已接受：{} 开始发送"],
    ["injoignable", "unreachable", "inaccesible", "无法连接"],
    ["pas de réponse", "no response", "sin respuesta", "无响应"],
    ["{} a accepté : vous êtes amis", "{} accepted: you're now friends", "{} aceptó: ahora sois amigos", "{} 已接受：你们现在是好友了"],
    ["{} veut devenir votre ami", "{} wants to be your friend", "{} quiere ser tu amigo", "{} 想加你为好友"],
    ["Ouvrez SendDirect pour accepter ou refuser.", "Open SendDirect to accept or decline.", "Abre SendDirect para aceptar o rechazar.", "打开 SendDirect 以接受或拒绝。"],
    ["{} n'est pas joignable pour l'instant : la demande partira dès que son appareil sera en ligne", "{} can't be reached right now: the request will be sent as soon as their device is online", "{} no está disponible ahora: la solicitud se enviará en cuanto su dispositivo esté en línea", "暂时无法连接 {}：对方设备上线后会立即发送请求"],
    ["Demande reçue par {} : en attente de sa réponse", "Request received by {}: waiting for their reply", "Solicitud recibida por {}: esperando su respuesta", "{} 已收到请求：等待对方回复"],
    ["{} a refusé votre demande d'ami", "{} declined your friend request", "{} rechazó tu solicitud de amistad", "{} 拒绝了你的好友请求"],
    ["{} vous a retiré de ses amis", "{} removed you from their friends", "{} te eliminó de sus amigos", "{} 已将你从好友中删除"],
    ["Lien refusé par {} : invalide, expiré ou désactivé. Demandez-lui un nouveau lien.", "Link rejected by {}: invalid, expired or deactivated. Ask them for a new link.", "Enlace rechazado por {}: no válido, caducado o desactivado. Pídele un enlace nuevo.", "{} 拒绝了该链接：链接无效、已过期或已停用。请向对方索取新链接。"],
    ["Interrompu : reprendra quand {} sera en ligne", "Interrupted: will resume when {} is online", "Interrumpido: se reanudará cuando {} esté en línea", "已中断：{} 上线后将继续"],
    ["Interrompu : reprendra automatiquement avec {}", "Interrupted: will resume automatically with {}", "Interrumpido: se reanudará solo con {}", "已中断：将与 {} 自动继续"],
    ["proposition différente de celle acceptée", "offer differs from the one accepted", "la propuesta es distinta de la aceptada", "与已接受的发送内容不同"],
    ["Échec : l'envoi a changé depuis l'acceptation", "Failed: the transfer changed after it was accepted", "Error: el envío cambió después de aceptarlo", "失败：接受后发送内容已更改"],
    ["trop d'envois attendent déjà une réponse ({} au plus)", "too many transfers are already awaiting a reply ({} max)", "demasiados envíos esperan ya una respuesta ({} como máximo)", "等待回复的发送过多（最多 {} 个）"],
    ["{} veut vous envoyer ce dossier ({} fichier)", "{} wants to send you this folder ({} file)", "{} quiere enviarte esta carpeta ({} archivo)", "{} 想向你发送此文件夹（{} 个文件）"],
    ["{} veut vous envoyer ce dossier ({} fichiers)", "{} wants to send you this folder ({} files)", "{} quiere enviarte esta carpeta ({} archivos)", "{} 想向你发送此文件夹（{} 个文件）"],
    ["{} veut vous envoyer ce fichier", "{} wants to send you this file", "{} quiere enviarte este archivo", "{} 想向你发送此文件"],
    ["{} veut vous envoyer un dossier", "{} wants to send you a folder", "{} quiere enviarte una carpeta", "{} 想向你发送一个文件夹"],
    ["{} veut vous envoyer un fichier", "{} wants to send you a file", "{} quiere enviarte un archivo", "{} 想向你发送一个文件"],
    ["{} veut vous envoyer « {} » ({})", "{} wants to send you “{}” ({})", "{} quiere enviarte «{}» ({})", "{} 想向你发送“{}”（{}）"],
    ["« {} » ({})", "“{}” ({})", "«{}» ({})", "“{}”（{}）"],
    ["Position de reprise invalide", "Invalid resume position", "Posición de reanudación no válida", "继续位置无效"],
    ["position de reprise invalide", "invalid resume position", "posición de reanudación no válida", "继续位置无效"],
    ["Envoi à {}", "Sending to {}", "Enviando a {}", "正在发送给 {}"],
    ["Envoi à {} échoué : {}", "Sending to {} failed: {}", "El envío a {} falló: {}", "发送给 {} 失败：{}"],
    ["Échec chez {} : {}", "Failed on {}'s side: {}", "Error en el equipo de {}: {}", "{} 那边失败：{}"],
    ["Refusé par {}", "Declined by {}", "Rechazado por {}", "已被 {} 拒绝"],
    ["Annulé par {}", "Cancelled by {}", "Cancelado por {}", "已被 {} 取消"],
    ["Reçu et vérifié par {}", "Received and verified by {}", "Recibido y verificado por {}", "{} 已接收并验证"],
    ["Réception depuis {}", "Receiving from {}", "Recibiendo de {}", "正在从 {} 接收"],
    ["Envoyé : confirmation attendue quand {} sera en ligne", "Sent: confirmation expected when {} is online", "Enviado: se espera la confirmación cuando {} esté en línea", "已发送：{} 上线后将确认"],
    ["Envoyé : {} termine l'enregistrement", "Sent: {} is finishing saving", "Enviado: {} está terminando de guardar", "已发送：{} 正在完成保存"],
    ["Reçu de {} et vérifié", "Received from {} and verified", "Recibido de {} y verificado", "已从 {} 接收并验证"],
    ["« {} » reçu de {}", "“{}” received from {}", "«{}» recibido de {}", "已从 {1} 收到“{0}”"],
    ["Disque plein : réception depuis {} mise en pause. Libérez de la place puis cliquez sur Reprendre.", "Disk full: receiving from {} paused. Free up space, then click Resume.", "Disco lleno: recepción de {} en pausa. Libera espacio y haz clic en Reanudar.", "磁盘已满：来自 {} 的接收已暂停。请释放空间后点击“继续”。"],
    ["Disque plein : libérez de la place puis cliquez sur Reprendre", "Disk full: free up space, then click Resume", "Disco lleno: libera espacio y haz clic en Reanudar", "磁盘已满：请释放空间后点击“继续”"],
    ["Réception depuis {} échouée : {}", "Receiving from {} failed: {}", "La recepción de {} falló: {}", "从 {} 接收失败：{}"],
    ["Lien impossible à créer : {}", "Couldn't create the link: {}", "No se pudo crear el enlace: {}", "无法创建链接：{}"],
    ["trop d'éléments dans l'envoi", "too many items in the transfer", "demasiados elementos en el envío", "发送的项目过多"],
    ["liste des fichiers invalide", "invalid file list", "lista de archivos no válida", "文件列表无效"],
    ["nom de fichier invalide dans la liste", "invalid file name in the list", "nombre de archivo no válido en la lista", "列表中有无效的文件名"],
    ["arborescence invalide", "invalid folder structure", "estructura de carpetas no válida", "文件夹结构无效"],
    ["chemin trop long dans le dossier ({}…)", "path too long in the folder ({}…)", "ruta demasiado larga en la carpeta ({}…)", "文件夹中的路径过长（{}…）"],
    ["dossier trop grand (chemins trop nombreux ou trop longs)", "folder too large (too many or too long paths)", "carpeta demasiado grande (demasiadas rutas o demasiado largas)", "文件夹过大（路径过多或过长）"],
    ["taille invalide", "invalid size", "tamaño no válido", "大小无效"],
    ["« {} » n'est ni un fichier ni un dossier", "“{}” is neither a file nor a folder", "«{}» no es ni un archivo ni una carpeta", "“{}”既不是文件也不是文件夹"],
    ["dossier trop grand : plus de {} éléments (envoyez-le en plusieurs fois)", "folder too large: more than {} items (send it in several parts)", "carpeta demasiado grande: más de {} elementos (envíala en varias partes)", "文件夹过大：超过 {} 项（请分几次发送）"],
    ["trop de fichiers dans ce dossier (envoyez-le en plusieurs fois)", "too many files in this folder (send it in several parts)", "demasiados archivos en esta carpeta (envíala en varias partes)", "此文件夹中的文件过多（请分几次发送）"],
    ["impossible d'ouvrir « {} » : {}", "couldn't open “{}”: {}", "no se pudo abrir «{}»: {}", "无法打开“{}”：{}"],
    ["« {} » a été modifié depuis l'envoi", "“{}” was modified after it was sent", "«{}» se modificó después del envío", "“{}”在发送后已被修改"],
    ["« {} » a été modifié pendant l'envoi", "“{}” was modified during the transfer", "«{}» se modificó durante el envío", "“{}”在发送过程中被修改"],
    ["fichier en cours de réception modifié", "the file being received was modified", "el archivo en recepción se modificó", "正在接收的文件已被修改"],
    ["la liste des fichiers ne correspond pas à la proposition", "the file list doesn't match the offer", "la lista de archivos no coincide con la propuesta", "文件列表与发送内容不符"],
    ["l'expéditeur envoie plus de données que prévu", "the sender is sending more data than expected", "el remitente envía más datos de lo previsto", "发送方发送的数据超出预期"],
    ["vérification échouée : les données reçues ne correspondent pas aux fichiers d'origine", "verification failed: the received data doesn't match the original files", "verificación fallida: los datos recibidos no coinciden con los archivos originales", "验证失败：接收的数据与原始文件不符"],
    ["impossible de mettre « {} » à sa place : {}", "couldn't move “{}” into place: {}", "no se pudo colocar «{}» en su sitio: {}", "无法将“{}”放到目标位置：{}"],
    ["message trop long", "message too long", "mensaje demasiado largo", "消息过长"],
    ["message invalide", "invalid message", "mensaje no válido", "消息无效"],
    ["identifiant invalide", "invalid identifier", "identificador no válido", "标识符无效"],
    ["impossible d'ouvrir la connexion réseau : {}", "couldn't open the network connection: {}", "no se pudo abrir la conexión de red: {}", "无法打开网络连接：{}"],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modeles_et_trous() {
        // (Tests en parallèle : la langue globale est réglée une seule fois ici)
        let l = Lang::Zh;
        assert_eq!(fill("已从 {1} 收到“{0}”", &["a.txt".into(), "Bob".into()]), "已从 Bob 收到“a.txt”");
        assert_eq!(translate("« a.txt » reçu de Bob", l, 0), "已从 Bob 收到“a.txt”");
        assert_eq!(translate("Échec : impossible d'ouvrir « C:\\x » : accès refusé", Lang::En, 0), "Failed: couldn't open “C:\\x”: accès refusé");
        assert_eq!(translate("Envoi à Bob échoué : message trop long", Lang::Es, 0), "El envío a Bob falló: mensaje demasiado largo");
        assert_eq!(translate("Refusé par Lucas", Lang::En, 0), "Declined by Lucas");
        // Inconnu : tel quel
        assert_eq!(translate("rien de connu", Lang::En, 0), "rien de connu");
        // Pas de trou vide
        assert_eq!(capture("Envoi à ", &["Envoi à ", ""]), None);
        // Chaque modèle a autant de trous dans chaque langue
        for e in STRINGS {
            let holes = |s: &str| s.matches("{}").count() + (0..9).filter(|k| s.contains(&format!("{{{k}}}"))).count();
            let n = holes(e[0]);
            for t in &e[1..] {
                assert_eq!(holes(t), n, "trous différents : {e:?}");
            }
        }
        // Pas deux fois la même clé
        let mut seen = std::collections::HashSet::new();
        for e in STRINGS {
            assert!(seen.insert(e[0]), "en double : {}", e[0]);
        }
    }

    #[test]
    fn langue_de_windows() {
        assert_eq!(Lang::from_primary_langid(0x040c), Lang::Fr, "français (France)");
        assert_eq!(Lang::from_primary_langid(0x080c), Lang::Fr, "français (Belgique)");
        assert_eq!(Lang::from_primary_langid(0x0c0a), Lang::Es);
        assert_eq!(Lang::from_primary_langid(0x0804), Lang::Zh);
        assert_eq!(Lang::from_primary_langid(0x0409), Lang::En);
        assert_eq!(Lang::from_primary_langid(0x0407), Lang::En, "allemand : anglais par défaut");
        assert_eq!(Lang::from_primary_langid(0), Lang::En);
        let names: std::collections::HashSet<&str> = Lang::ALL.iter().map(|l| l.native_name()).collect();
        assert_eq!(names.len(), 4);
        for (i, l) in Lang::ALL.iter().enumerate() {
            assert_eq!(l.idx(), i);
        }
    }

    #[test]
    fn trous_remplis() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(fill("{} et {}", &a(&["a", "b"])), "a et b");
        assert_eq!(fill("{1} puis {0}", &a(&["a", "b"])), "b puis a");
        assert_eq!(fill("{} et {}", &a(&["a"])), "a et ", "argument manquant : vide");
        assert_eq!(fill("{x} {", &a(&["a"])), "{x} {", "accolades ordinaires gardées");
        assert_eq!(fill("sans trou", &a(&["a"])), "sans trou");
        assert_eq!(fill("{9}", &a(&["a"])), "");
        assert_eq!(fill("", &[]), "");
    }

    #[test]
    fn morceaux_captures() {
        assert_eq!(capture("de Bob à Zoé", &["de ", " à ", ""]), Some(vec!["Bob", "Zoé"]));
        assert_eq!(capture("« x » reçu", &["« ", " » reçu"]), Some(vec!["x"]));
        assert_eq!(capture("autre chose", &["de ", " à ", ""]), None);
        assert_eq!(capture("de  à Zoé", &["de ", " à ", ""]), None, "trou vide refusé");
        assert_eq!(capture("« x » reçu en plus", &["« ", " » reçu"]), None);
    }

    #[test]
    fn traductions_completes() {
        for e in STRINGS {
            for (i, t) in e.iter().enumerate() {
                assert!(!t.trim().is_empty(), "traduction vide ({i}) : {}", e[0]);
            }
            // Le chinois n'est pas resté en français (sauf noms propres et symboles)
            if e[0].chars().filter(|c| c.is_alphabetic()).count() > 12 {
                assert_ne!(e[3], e[0], "non traduit : {}", e[0]);
            }
        }
        for l in [Lang::En, Lang::Es, Lang::Zh] {
            assert_eq!(translate("Envoyer", l, 0), tables().exact["Envoyer"][l.idx()]);
            assert_eq!(translate("", l, 0), "");
        }
        assert_eq!(translate("Message de Bob", Lang::En, 0), "Message from Bob");
        assert_eq!(translate("Bob vous a envoyé un message", Lang::Es, 0), "Bob te ha enviado un mensaje");
    }
}
