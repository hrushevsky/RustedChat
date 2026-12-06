//! Working with the models of a provider: listing, downloading, deleting, unloading.

use super::*;

impl ChatApp {
    pub(super) fn ollama_client(&self, idx: usize) -> Result<OllamaClient, String> {
        let slot = self.slots.get(idx).ok_or("no such provider")?;
        let key = slot.config.api_key()?;
        OllamaClient::new(&slot.config, key).map_err(|e| e.to_string())
    }

    pub(super) fn open_models(&mut self) {
        let idx = self.selected_provider;
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        self.models_dialog = Some(ModelsDialog::new(idx, slot.config.name.clone()));
        self.refresh_ollama_info(idx);
    }

    fn refresh_ollama_info(&mut self, idx: usize) {
        if let Some(dialog) = &mut self.models_dialog
            && dialog.provider == idx
        {
            dialog.info = InfoState::Loading;
        }
        self.request_ollama_info(idx);
    }

    /// Asks the server again without blanking the window meanwhile.
    fn request_ollama_info(&mut self, idx: usize) {
        self.models_polled = std::time::Instant::now();
        let client = match self.ollama_client(idx) {
            Ok(c) => c,
            Err(e) => {
                if let Some(dialog) = &mut self.models_dialog {
                    dialog.info = InfoState::Failed(e);
                }
                return;
            }
        };
        let tx = self.events_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.rt.spawn(async move {
            let result = client.info().await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::OllamaInfo {
                provider: idx,
                result,
            });
            ctx.request_repaint();
        });
    }

    /// Starts downloading `name` on provider `idx`; one download at a time.
    pub(super) fn start_pull(&mut self, idx: usize, name: String) {
        if self.pull.is_some() {
            return;
        }
        let client = match self.ollama_client(idx) {
            Ok(c) => c,
            Err(e) => {
                if let Some(dialog) = &mut self.models_dialog {
                    dialog.error = Some(e);
                }
                return;
            }
        };
        let id = self.next_pull_id;
        self.next_pull_id += 1;
        let cancel = CancellationToken::new();
        self.pull = Some(PullState::new(id, idx, name.clone(), cancel.clone()));

        let tx = self.events_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.rt.spawn(async move {
            let send = |update| {
                let _ = tx.send(UiEvent::Pull { id, update });
                ctx.request_repaint();
            };
            let mut stream = match client.pull(&name).await {
                Ok(s) => s,
                Err(e) => return send(PullUpdate::Failed(e.to_string())),
            };
            loop {
                let item = tokio::select! {
                    _ = cancel.cancelled() => return send(PullUpdate::Cancelled),
                    item = stream.next() => item,
                };
                match item {
                    // Dropping the stream (by returning) stops the download on the server.
                    None => return,
                    Some(Ok(event)) => send(PullUpdate::Event(event)),
                    Some(Err(e)) => return send(PullUpdate::Failed(e.to_string())),
                }
            }
        });
    }

    pub(super) fn on_pull_update(&mut self, id: u64, update: PullUpdate) {
        if self.pull.as_ref().is_none_or(|p| p.id != id) {
            return; // an old download
        }
        match update {
            PullUpdate::Event(PullEvent::Progress {
                status,
                digest,
                completed,
                total,
            }) => {
                if let Some(p) = &mut self.pull {
                    p.update(status, digest, completed, total);
                }
            }
            PullUpdate::Event(PullEvent::Success) => {
                let Some(done) = self.pull.take() else { return };
                if let Some(dialog) = &mut self.models_dialog {
                    dialog.finished = Some(done.name.clone());
                    dialog.error = None;
                } else {
                    self.entries.push(Entry::Notice(format!(
                        "Model {} is downloaded. Pick it in the model list.",
                        done.name
                    )));
                }
                // Show it in the model dropdown and in the installed list.
                if done.provider < self.slots.len() {
                    self.start_provider(done.provider, &self.egui_ctx.clone());
                    self.refresh_ollama_info(done.provider);
                }
            }
            PullUpdate::Failed(message) => {
                let Some(failed) = self.pull.take() else {
                    return;
                };
                if let Some(dialog) = &mut self.models_dialog {
                    dialog.error = Some(message);
                } else {
                    self.entries.push(Entry::Error(format!(
                        "Downloading {} failed: {message}",
                        failed.name
                    )));
                }
            }
            PullUpdate::Cancelled => {
                if let Some(c) = self.pull.take() {
                    self.entries.push(Entry::Notice(format!(
                        "Download of {} cancelled. Starting it again resumes where it stopped.",
                        c.name
                    )));
                }
            }
        }
    }

    /// Deletes an installed model (the user already confirmed in the window).
    pub(super) fn start_delete(&mut self, idx: usize, name: String) {
        if self.models_dialog.is_none() {
            return;
        }
        // A running reply would fail half way if its model vanished.
        let in_use = self.turn.is_some()
            && idx == self.selected_provider
            && self
                .slots
                .get(idx)
                .and_then(|s| s.selected_model.as_deref())
                == Some(name.as_str());
        let downloading = self
            .pull
            .as_ref()
            .is_some_and(|p| p.provider == idx && p.name == name);
        let client = self.ollama_client(idx);
        let Some(dialog) = &mut self.models_dialog else {
            return;
        };
        if dialog.deleting.is_some() {
            return;
        }
        if in_use {
            dialog.delete_error =
                Some("the chat is using this model right now; wait for the reply to finish".into());
            return;
        }
        if downloading {
            dialog.delete_error = Some("this model is being downloaded; cancel that first".into());
            return;
        }
        let client = match client {
            Ok(c) => c,
            Err(e) => {
                dialog.delete_error = Some(e);
                return;
            }
        };
        dialog.deleting = Some(name.clone());
        let tx = self.events_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.rt.spawn(async move {
            let result = client.delete(&name).await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::ModelDeleted {
                provider: idx,
                name,
                result,
            });
            ctx.request_repaint();
        });
    }

    /// Frees the memory of a loaded model.
    pub(super) fn start_unload(&mut self, idx: usize, name: String) {
        let client = self.ollama_client(idx);
        let Some(dialog) = &mut self.models_dialog else {
            return;
        };
        if dialog.unloading.is_some() {
            return;
        }
        let client = match client {
            Ok(c) => c,
            Err(e) => {
                dialog.unload_error = Some(e);
                return;
            }
        };
        dialog.unloading = Some(name.clone());
        let tx = self.events_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.rt.spawn(async move {
            let result = client.unload(&name).await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::ModelUnloaded {
                provider: idx,
                name,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn on_model_unloaded(
        &mut self,
        idx: usize,
        name: String,
        result: Result<(), String>,
    ) {
        if let Some(dialog) = &mut self.models_dialog
            && dialog.provider == idx
        {
            dialog.unloading = None;
            if let Err(e) = result {
                dialog.unload_error = Some(e);
            }
        } else if let Err(e) = result {
            self.entries
                .push(Entry::Error(format!("Unloading {name} failed: {e}")));
        }
        // The list of what is in memory changes either way.
        if idx < self.slots.len() {
            self.refresh_ollama_info(idx);
        }
    }

    pub(super) fn on_model_deleted(
        &mut self,
        idx: usize,
        name: String,
        result: Result<(), String>,
    ) {
        let ok = result.is_ok();
        if let Some(dialog) = &mut self.models_dialog
            && dialog.provider == idx
        {
            dialog.deleting = None;
            match result {
                Ok(()) => dialog.deleted = Some(name),
                Err(e) => dialog.delete_error = Some(e),
            }
        } else if let Err(e) = result {
            self.entries
                .push(Entry::Error(format!("Deleting {name} failed: {e}")));
        }
        if ok && idx < self.slots.len() {
            // Drop it from the model dropdown and from the installed list.
            self.start_provider(idx, &self.egui_ctx.clone());
            self.refresh_ollama_info(idx);
        }
    }

    /// Selects a model of the current provider by name (when it is known).
    pub(super) fn use_model(&mut self, name: String) {
        if self.chat_started() {
            self.entries.push(Entry::Notice(format!(
                "This chat keeps its model. {name} will be selected when you start a new chat."
            )));
            self.pending_select = Some(name);
            return;
        }
        if let Some(slot) = self.slots.get_mut(self.selected_provider)
            && slot.models.iter().any(|m| m.id == name)
        {
            slot.selected_model = Some(name);
            self.detect_context(self.selected_provider);
        } else {
            self.pending_select = Some(name);
        }
    }

    /// Keeps the memory note of the top bar current (Ollama servers only).
    pub(super) fn poll_memory(&mut self, ctx: &egui::Context) {
        let idx = self.selected_provider;
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        if slot.not_ollama
            || slot.provider.is_err()
            || matches!(slot.backend, Some(BackendStatus::Starting))
        {
            return;
        }
        if self.memory_polled.elapsed() >= Self::MEMORY_POLL {
            self.memory_polled = std::time::Instant::now();
            self.request_ollama_info(idx);
        }
        ctx.request_repaint_after(Self::MEMORY_POLL);
    }

    pub(super) fn handle_models(&mut self, ctx: &egui::Context) {
        // Memory changes by itself (a chat loads a model, the server unloads an
        // idle one), so keep the open window current.
        if let Some(dialog) = &self.models_dialog
            && matches!(dialog.info, InfoState::Ready(_))
            && dialog.unloading.is_none()
        {
            if self.models_polled.elapsed() >= Self::MODELS_POLL {
                let idx = dialog.provider;
                self.request_ollama_info(idx);
            }
            ctx.request_repaint_after(Self::MODELS_POLL);
        }
        let Some(dialog) = &mut self.models_dialog else {
            return;
        };
        let pull = self.pull.as_ref().filter(|p| p.provider == dialog.provider);
        match dialog.show(ctx, pull) {
            ModelsAction::None => {}
            ModelsAction::Close => self.models_dialog = None,
            ModelsAction::Refresh => {
                let idx = dialog.provider;
                self.refresh_ollama_info(idx);
            }
            ModelsAction::Pull(name) => {
                let idx = dialog.provider;
                self.start_pull(idx, name);
            }
            ModelsAction::CancelPull => {
                if let Some(p) = &self.pull {
                    p.cancel.cancel();
                }
            }
            ModelsAction::Use(name) => {
                self.use_model(name);
                self.models_dialog = None;
            }
            ModelsAction::Delete(name) => {
                let idx = dialog.provider;
                self.start_delete(idx, name);
            }
            ModelsAction::Unload(name) => {
                let idx = dialog.provider;
                self.start_unload(idx, name);
            }
        }
    }
}
