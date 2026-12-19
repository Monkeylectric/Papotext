import { useState, useEffect } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useTranslation } from "react-i18next";
import { Mic, ClipboardList, Settings as SettingsLucid, Sun, Moon, Loader2, Download } from "lucide-react";
import { useUpdater } from "@hooks/useUpdater";
import { useQueue } from "@hooks/useQueue";
import logo from "@assets/logo.svg";
import Main from "@pages/Main/Main";
import History from "@pages/History/History";
import Settings from "@pages/Settings/Settings";
import ConfirmModal from "@components/ConfirmModal/ConfirmModal";
import styles from "./App.module.css";

function App() {
    const [page, setPage] = useState("main");
    const [theme, setTheme] = useState(() => {
        return localStorage.getItem("theme") || "auto";
    });
    const { t }                                             = useTranslation();
    const [transcriptionError, setTranscriptionError]       = useState("");
    const [cancelTarget, setCancelTarget]                   = useState(null); // id à confirmer
    const { updateVersion }                                 = useUpdater();
    const queue                                             = useQueue();

    // Valeurs DÉRIVÉES de la file, recalculées à chaque rendu : pas de state séparé
    // qui risquerait de ne plus correspondre à la liste
    const running        = queue.items.find(item => item.status === "running");
    const pendingCount   = queue.items.filter(item => item.status === "pending").length;
    const isTranscribing = running !== undefined;
    
    useEffect(() => {
        if (theme === "auto") {
            document.documentElement.removeAttribute("data-theme");
        } else {
            document.documentElement.setAttribute("data-theme", theme);
        }

        localStorage.setItem("theme", theme);
    }, [theme]);
    
    function toggleTheme() {
        setTheme(t => {
            if (t === "auto" || t === "light") return "dark";

            return "light";
        });
    }

    // Un fichier en attente est retiré sans confirmation : rien n'est perdu.
    // Un fichier en cours demande confirmation : le texte déjà transcrit serait perdu
    function requestCancel(item) {
        if (item.status === "running") {
            setCancelTarget(item.id);
        } else {
            queue.cancel(item.id).catch(e => console.error("Annulation impossible :", e));
        }
    }
    
    const isDark = theme === "dark" ||
        (theme === "auto" && window.matchMedia("(prefers-color-scheme: dark)").matches);

    const navItems = [
        { id: "main",     icon: <Mic size={17} />,          label: `${t("nav.transcription")}`, badge: isTranscribing },
        { id: "history",  icon: <ClipboardList size={17} />, label: `${t("nav.history")}` },
        { id: "settings", icon: <SettingsLucid size={17} />, label: `${t("nav.settings")}` },
    ];
    
    return (
        <div className={styles.app}>
            {cancelTarget !== null && (
                <ConfirmModal
                    title={t("confirm.cancelTranscription")}
                    message={t("confirm.cancelTranscriptionMsg")}
                    onConfirm={() => {
                        queue.cancel(cancelTarget).catch(e => console.error("Annulation impossible :", e));
                        setCancelTarget(null);
                    }}
                    onCancel={() => setCancelTarget(null)}
                    confirmLabel={t("confirm.cancelTranscriptionBtn")}
                />
            )}

            {/* Sidebar */}
            <aside className={styles.sidebar}>
                <div className={styles.sidebarTitle}>
                    <img src={logo} alt="Papotext" height={30} /> Papotext
                </div>
        
                <nav>
                {navItems.map(item => (
                    <button
                        key={item.id}
                        className={`${styles.navButton} ${page === item.id ? styles.navButtonActive : ""}`}
                        onClick={() => setPage(item.id)}
                    >
                        {item.icon} {item.label}
                        {item.badge && (
                            <span className={styles.navBadge}>
                                <Loader2 size={12} className="spinning" />
                            </span>
                        )}
                    </button>
                ))}
                </nav>

                {isTranscribing && page !== "main" && (
                    <div className={styles.transcribingBanner}>
                        <Loader2 size={13} className="spinning" />
                        <span>
                            {t("main.transcribing")} - {running.percent}%
                            {pendingCount > 0 && ` (${t("queue.pendingCount", { count: pendingCount })})`}
                        </span>
                    </div>
                )}

                {updateVersion && (
                    <div className={styles.updateBanner}>
                        <span>{t("update.available", { version: updateVersion })}</span>
                        <button 
                            className={styles.updateLink}
                            onClick={() => openUrl("https://papotext.com/")}
                        >
                            <Download size={12} /> {t("update.download")}
                        </button>
                    </div>
                )}
        
                <div className={styles.themeToggle}>
                    <button className={styles.themeButton} onClick={toggleTheme}>
                        {isDark ? <><Sun size={15} /> {t("theme.light")}</> : <><Moon size={15} /> {t("theme.dark")}</>}
                    </button>
                </div>
            </aside>
        
            {/* Contenu */}
            <main className={styles.content}>
                {page === "main" && (
                    <Main
                        queue={queue}
                        onCancelQueueItem={requestCancel}
                        transcriptionError={transcriptionError}
                        onErrorChange={setTranscriptionError}
                    />
                )}
                {page === "history"  && <History />}
                {page === "settings" && <Settings />}
            </main>
        </div>
    );
}

export default App;
