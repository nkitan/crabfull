use eframe::{egui, App, Frame};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use std::collections::VecDeque;
use regex::Regex;
use clap::Parser;

/// Streaming log viewer with real-time search capabilities
#[derive(Parser)]
#[command(author, version, about)]
struct Args {
    /// Path to the log file to monitor
    #[arg(default_value = "log.txt")]
    log_file: String,

    /// Number of lines to keep in memory buffer
    #[arg(short, long, default_value = "1000000")]
    buffer_size: usize,

    /// Sleep duration in milliseconds when no new content (default: 10)
    #[arg(long, default_value = "10")]
    idle_sleep: u64,

    /// Sleep duration in milliseconds when error occurs (default: 100)
    #[arg(long, default_value = "100")]
    error_sleep: u64,
}

#[derive(Default)]
struct SearchState {
    query: String,
    regex: Option<Regex>,
    matches: Vec<usize>,  // Line numbers of matches
    current_match: Option<usize>,
}

impl SearchState {
    fn update_search(&mut self, new_query: String, use_regex: bool) -> Option<String> {
        self.query = new_query;
        self.regex = if self.query.is_empty() {
            None
        } else if use_regex {
            match Regex::new(&self.query) {
                Ok(re) => Some(re),
                Err(e) => {
                    self.query = String::new();
                    return Some(format!("Invalid regex: {}", e));
                }
            }
        } else {
            // This should never fail as we're escaping the pattern
            Some(Regex::new(&regex::escape(&self.query)).expect("Failed to create literal regex"))
        };
        self.matches.clear();
        self.current_match = None;
        None
    }
    
    fn matches_pattern(&self, text: &str) -> bool {
        self.regex.as_ref().map_or(false, |re| re.is_match(text))
    }
}

/// A circular buffer that stores a fixed number of log lines
struct CircularLogBuffer {
    buffer: VecDeque<String>,
    capacity: usize,
    total_lines: usize,  // Keep track of total lines seen
    window_cache: Vec<(usize, String)>, // Cache for get_window operations
}

impl CircularLogBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            buffer: VecDeque::with_capacity(capacity),
            capacity,
            total_lines: 0,
            window_cache: Vec::with_capacity(100), // Initial capacity for typical display
        }
    }

    fn push(&mut self, line: String) {
        if self.buffer.len() >= self.capacity {
            self.buffer.pop_front();
        }
        self.buffer.push_back(line);
        self.total_lines += 1;
    }

    fn total_lines(&self) -> usize {
        self.total_lines
    }

    fn get_window(&mut self, start: usize, end: usize) -> &[(usize, String)] {
        let buffer_start = self.total_lines.saturating_sub(self.buffer.len());
        let visible_start = start.saturating_sub(buffer_start);
        let visible_count = end.saturating_sub(start);
        
        // Clear and reuse the cache
        self.window_cache.clear();
        
        // Fill the cache with visible lines
        for (i, line) in self.buffer
            .iter()
            .skip(visible_start)
            .take(visible_count)
            .enumerate()
        {
            self.window_cache.push((start + i, line.clone()));
        }
        
        &self.window_cache
    }
}

/// The main application state
struct LogViewerApp {
    log_buffer: Arc<Mutex<CircularLogBuffer>>,
    scroll_offset: f32,
    target_line: Option<usize>,  // Target line number for manual scrolling
    visible_lines_count: usize,
    search: SearchState,
    use_regex: bool,
    autoscroll: bool,
    paused: Arc<Mutex<bool>>,
    jump_to_line: String,
}

impl App for LogViewerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut Frame) {
        ctx.request_repaint();

        // Handle keyboard shortcuts
        if ctx.input(|i| i.modifiers.command) {
            if ctx.input(|i| i.key_pressed(egui::Key::F)) {
                // Focus search box
                ctx.memory_mut(|mem| mem.request_focus(egui::Id::new("search_box")));
            } else if ctx.input(|i| i.key_pressed(egui::Key::P)) {
                // Toggle pause
                if let Ok(mut state) = self.paused.lock() {
                    *state = !*state;
                }
            } else if ctx.input(|i| i.key_pressed(egui::Key::End)) {
                // Jump to bottom
                self.autoscroll = true;
                self.scroll_offset = 1.0;
                if let Ok(mut state) = self.paused.lock() {
                    *state = false;
                }
            }
        }

        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // Search box with flex grow
                let search_edit = egui::TextEdit::singleline(&mut self.search.query)
                    .id(egui::Id::new("search_box"))  // Add ID for focus control
                    .desired_width(ui.available_width() - 350.0) // Reserve more space for buttons
                    .hint_text("Search logs... (Ctrl+F)");
                let search_response = ui.add(search_edit);

                ui.add_space(8.0);
                let regex_response = ui.add(egui::SelectableLabel::new(
                    self.use_regex,
                    "Regex"
                ));
                
                // Add clear search button
                let clear_btn = ui.add_sized(
                    egui::vec2(24.0, 24.0),
                    egui::Button::new("×")
                );
                if clear_btn.clicked() || 
                   (self.search.query.len() > 0 && ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
                    self.search.query.clear();
                    if let Some(error) = self.search.update_search(String::new(), self.use_regex) {
                        ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(255, 100, 100)));
                    }
                }
                if clear_btn.hovered() {
                    egui::show_tooltip(ui.ctx(), egui::Id::new("clear_tooltip"), |ui| {
                        ui.label("Clear search (Esc)");
                    });
                }
                
                // Handle regex toggle
                if regex_response.clicked() {
                    self.use_regex = !self.use_regex;
                }
                
                // Update search when query changes or regex mode toggles
                if search_response.changed() || regex_response.clicked() {
                    if let Some(error) = self.search.update_search(self.search.query.clone(), self.use_regex) {
                        ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(255, 100, 100)));
                    }
                }

                if !self.search.query.is_empty() {
                    ui.add_space(8.0);
                    // Navigation buttons with fixed width
                    let btn_size = egui::vec2(30.0, 24.0);
                    let prev_btn = ui.add_sized(btn_size, egui::Button::new("⬆"));
                    if prev_btn.hovered() {
                        egui::show_tooltip(ui.ctx(), egui::Id::new("prev_tooltip"), |ui| {
                            ui.label("Previous match (Shift+F3)");
                        });
                    }
                    ui.add_space(2.0);
                    let next_btn = ui.add_sized(btn_size, egui::Button::new("⬇"));
                    if next_btn.hovered() {
                        egui::show_tooltip(ui.ctx(), egui::Id::new("next_tooltip"), |ui| {
                            ui.label("Next match (F3)");
                        });
                    }
                    ui.add_space(8.0);
                    
                    // Handle keyboard navigation
                    let f3_pressed = ctx.input(|i| i.key_pressed(egui::Key::F3));
                    let shift_f3_pressed = f3_pressed && ctx.input(|i| i.modifiers.shift);

                    // If F3 is pressed, simulate button clicks
                    let nav_action = if shift_f3_pressed {
                        prev_btn.clicked() || true // Treat as if prev button was clicked
                    } else if f3_pressed {
                        next_btn.clicked() || true // Treat as if next button was clicked
                    } else {
                        prev_btn.clicked() || next_btn.clicked()
                    };
                    
                    // Handle search navigation
                    let mut found_matches = self.search.matches.clone();
                    found_matches.sort_unstable();
                    
                    // Display match count before handling navigation
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(format!("{} matches", found_matches.len()));
                    });
                    
                    if nav_action {
                        if shift_f3_pressed || prev_btn.clicked() {
                            if let Some(current) = self.search.current_match {
                                if let Some(&prev) = found_matches.iter().rev().find(|&&i| i < current) {
                                    self.search.current_match = Some(prev);
                                    self.autoscroll = false;
                                    self.target_line = Some(prev);
                                    self.scroll_offset = prev as f32 / self.log_buffer.lock().unwrap().total_lines() as f32;
                                }
                            } else if !found_matches.is_empty() {
                                let last = *found_matches.last().unwrap();
                                self.search.current_match = Some(last);
                                self.autoscroll = false;
                                self.target_line = Some(last);
                                self.scroll_offset = last as f32 / self.log_buffer.lock().unwrap().total_lines() as f32;
                            }
                        } else {
                            if let Some(current) = self.search.current_match {
                                if let Some(&next) = found_matches.iter().find(|&&i| i > current) {
                                    self.search.current_match = Some(next);
                                    self.scroll_offset = next as f32 / self.log_buffer.lock().unwrap().total_lines() as f32;
                                }
                            } else if !found_matches.is_empty() {
                                let first = *found_matches.first().unwrap();
                                self.search.current_match = Some(first);
                                self.autoscroll = false;
                                self.target_line = Some(first);
                                self.scroll_offset = first as f32 / self.log_buffer.lock().unwrap().total_lines() as f32;
                            }
                        }
                    }
                }
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let btn_size = egui::vec2(120.0, 28.0);
                    let small_btn_size = egui::vec2(80.0, 28.0);
                    
                    // File reading control
                    let mut pause_state_changed = false;
                    let current_pause_state = match self.paused.lock() {
                        Ok(guard) => *guard,
                        Err(_) => {
                            ui.label(egui::RichText::new("Warning: Pause control unavailable")
                                .color(egui::Color32::from_rgb(255, 100, 100)));
                            false
                        }
                    };
                    
                    if ui.add_sized(btn_size, egui::Button::new(
                        if current_pause_state { "▶ Resume Reading" } else { "⏸ Pause Reading" }
                    )).clicked() {
                        // Update the state with proper error handling
                        match self.paused.lock() {
                            Ok(mut state) => {
                                *state = !current_pause_state;
                                pause_state_changed = true;
                            }
                            Err(_) => {
                                ui.label(egui::RichText::new("Error: Could not update pause state")
                                    .color(egui::Color32::from_rgb(255, 100, 100)));
                            }
                        }
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Scroll controls
                    let buffer = self.log_buffer.lock().unwrap();
                    let total_lines = buffer.total_lines();
                    let max_scroll = total_lines.saturating_sub(self.visible_lines_count);
                    drop(buffer);

                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            // Jump to specific line control
                            ui.label("Line:");
                            let response = ui.add_sized(
                                egui::vec2(60.0, 24.0),
                                egui::TextEdit::singleline(&mut self.jump_to_line)
                                    .hint_text("number")
                            );
                            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                if let Ok(line_num) = self.jump_to_line.parse::<usize>() {
                                    if line_num > 0 && line_num <= total_lines {
                                        self.autoscroll = false;
                                        self.target_line = Some(line_num.saturating_sub(1));
                                        self.scroll_offset = ((line_num - 1) as f32) / max_scroll.max(1) as f32;
                                        self.jump_to_line.clear();
                                    } else {
                                        ui.label(egui::RichText::new(format!("Line number must be between 1 and {}", total_lines))
                                            .color(egui::Color32::from_rgb(255, 100, 100)));
                                    }
                                } else {
                                    ui.label(egui::RichText::new("Invalid line number")
                                        .color(egui::Color32::from_rgb(255, 100, 100)));
                                }
                            }
                            
                            // Bottom jump button
                            if ui.add_sized(egui::vec2(80.0, 24.0), egui::Button::new("Bottom")).clicked() {
                                self.autoscroll = true;
                                self.scroll_offset = 1.0;
                                // Unpause when clicking Bottom to ensure we see new content
                                if let Ok(mut state) = self.paused.lock() {
                                    *state = false;
                                }
                            }

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);

                            ui.label("Jump:");
                            for &amount in &[100, 1000, 10000] {
                                let label = match amount {
                                    100 => "100",
                                    1000 => "1K",
                                    10000 => "10K",
                                    _ => unreachable!(),
                                };

                                ui.vertical(|ui| {
                                    // Up button
                                    if ui.add_sized(small_btn_size, egui::Button::new(format!("⬆ {}", label))).clicked() {
                                        self.autoscroll = false;
                                        let current = self.target_line.unwrap_or_else(|| (self.scroll_offset * max_scroll as f32) as usize);
                                        let new_pos = current.saturating_sub(amount);
                                        self.target_line = Some(new_pos);
                                        self.scroll_offset = new_pos as f32 / max_scroll.max(1) as f32;
                                    }
                                    // Down button
                                    if ui.add_sized(small_btn_size, egui::Button::new(format!("⬇ {}", label))).clicked() {
                                        self.autoscroll = false;
                                        let current = self.target_line.unwrap_or_else(|| (self.scroll_offset * max_scroll as f32) as usize);
                                        let new_pos = (current + amount).min(max_scroll);
                                        self.target_line = Some(new_pos);
                                        self.scroll_offset = new_pos as f32 / max_scroll.max(1) as f32;
                                    }
                                });
                                ui.add_space(4.0);
                            }
                        });
                    });

                    ui.add_space(16.0);
                    
                    // Show status information in right side of bottom panel
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let buffer = self.log_buffer.lock().unwrap();
                        let total_lines = buffer.total_lines();
                        let max_scroll = total_lines.saturating_sub(self.visible_lines_count);
                        let target_line = (self.scroll_offset * max_scroll as f32) as usize;
                        let oldest_line = total_lines.saturating_sub(buffer.capacity);
                        
                        // Use consistent position calculation with main view
                        let current_pos = if self.autoscroll {
                            max_scroll
                        } else {
                            target_line.clamp(oldest_line, max_scroll)
                        };
                        let start_line = current_pos + 1;
                        let end_line = (start_line + self.visible_lines_count - 1).min(total_lines);
                        drop(buffer);
                        
                        // Show total lines
                        ui.label(format!("Lines {}-{} of {}", start_line, end_line, total_lines));
                        
                        ui.separator();
                        
                        // Show auto-scroll indicator
                        if self.autoscroll {
                            ui.label(egui::RichText::new("📥 Auto-scrolling")
                                .color(egui::Color32::from_rgb(100, 255, 100)));
                        }
                        
                        // Show pause status
                        if current_pause_state {
                            ui.separator();
                            ui.label(egui::RichText::new("⏸ Paused")
                                .color(egui::Color32::from_rgb(255, 180, 100)));
                        }
                    });
                });
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            // Calculate visible lines based on UI height and text size
            let text_height = ui.text_style_height(&egui::TextStyle::Monospace);
            self.visible_lines_count = (ui.available_height() / text_height) as usize;

            let scroll_area = egui::ScrollArea::vertical()
                .max_height(f32::INFINITY)
                .auto_shrink([false; 2]);

            scroll_area.show(ui, |ui| {
                let mut buffer = self.log_buffer.lock().unwrap();
                let total_lines = buffer.total_lines();
                
                // Calculate scroll boundaries
                let max_scroll = total_lines.saturating_sub(self.visible_lines_count);
                let oldest_line = total_lines.saturating_sub(buffer.capacity);
                
                // Update target line if it doesn't exist and we're not autoscrolling
                if self.target_line.is_none() && !self.autoscroll {
                    self.target_line = Some((self.scroll_offset * max_scroll as f32) as usize);
                }
                
                // Determine current position with proper bounds
                let current_pos = if self.autoscroll {
                    max_scroll  // When autoscrolling, always show the latest content
                } else {
                    // When manually scrolling, use the target line
                    self.target_line.unwrap_or(0).clamp(oldest_line, max_scroll)
                };
                
                // Calculate window of lines to display
                let start_line = current_pos;
                let end_line = start_line + self.visible_lines_count;
                let visible_lines = buffer.get_window(start_line, end_line);
                
                // First pass: collect matches
                if !self.search.query.is_empty() {
                    self.search.matches.clear();
                    for &(line_num, ref line) in visible_lines {
                        if self.search.matches_pattern(line) {
                            self.search.matches.push(line_num);
                        }
                    }
                    self.search.matches.sort_unstable();
                }

                // Second pass: display lines with highlighting
                for &(line_num, ref line) in visible_lines {
                    ui.horizontal(|ui| {
                        // Line number with monospace formatting
                        ui.label(egui::RichText::new(format!("{:>6} │ ", line_num + 1))
                            .monospace());
                        
                        // Add red indicator for lines with matches
                        if self.search.matches.contains(&line_num) {
                            ui.label(egui::RichText::new("•")
                                .color(egui::Color32::from_rgb(255, 50, 50)));
                        } else {
                            ui.label(" ");
                        }

                        // Line content with partial highlighting for matches
                        if !self.search.query.is_empty() {
                            if let Some(re) = &self.search.regex {
                                let mut last_end = 0;
                                let mut fragments = Vec::new();
                                
                                // Find all matches and create text fragments
                                for m in re.find_iter(line) {
                                    // Add non-matching text before this match
                                    if m.start() > last_end {
                                        fragments.push(
                                            egui::RichText::new(&line[last_end..m.start()])
                                                .monospace()
                                        );
                                    }
                                    // Add the matched text with highlighting
                                    fragments.push(
                                        egui::RichText::new(&line[m.start()..m.end()])
                                            .monospace()
                                            .background_color(
                                                if Some(line_num) == self.search.current_match {
                                                    egui::Color32::from_rgb(100, 100, 0)
                                                } else {
                                                    egui::Color32::from_rgb(60, 60, 0)
                                                }
                                            )
                                    );
                                    last_end = m.end();
                                }
                                // Add any remaining text after the last match
                                if last_end < line.len() {
                                    fragments.push(
                                        egui::RichText::new(&line[last_end..])
                                            .monospace()
                                    );
                                }
                                
                                // Display all fragments in a single horizontal group
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;  // Remove spacing between fragments
                                    for fragment in fragments {
                                        ui.label(fragment);
                                    }
                                });
                            } else {
                                ui.label(egui::RichText::new(line).monospace());
                            }
                        } else {
                            ui.label(egui::RichText::new(line).monospace());
                        }
                    });
                }

                // Handle scrolling
                // Handle both mouse wheel scrolling and drag scrolling
                let scroll_delta = ui.input(|i| i.raw_scroll_delta.y);
                let is_dragging = ui.input(|i| i.pointer.primary_down());
                let pointer_moved = ui.input(|i| i.pointer.delta().y != 0.0);
                
                // Disable autoscroll if user interacts with scrolling
                if (scroll_delta != 0.0) || (is_dragging && pointer_moved) {
                    self.autoscroll = false;
                    
                        // Update scroll position based on input
                    if scroll_delta != 0.0 {
                        let line_delta = scroll_delta / text_height;
                        let target = self.target_line.unwrap_or_else(|| (self.scroll_offset * max_scroll as f32) as usize);
                        let new_target = (target as f32 - line_delta) as usize;
                        self.target_line = Some(new_target);
                        // Update scroll_offset to match the target for other UI elements
                        self.scroll_offset = (new_target as f32 / max_scroll.max(1) as f32).clamp(0.0, 1.0);
                    }
                }

                // Make the entire area interactive for drag scrolling
                ui.allocate_rect(ui.available_rect_before_wrap(), egui::Sense::click_and_drag());
            });
        });
    }
}

fn main() -> eframe::Result<()> {
    let args = Args::parse();
    
    let log_buffer = Arc::new(Mutex::new(CircularLogBuffer::new(args.buffer_size)));
    let log_buffer_clone = log_buffer.clone();
    let log_path = args.log_file.clone();
    let paused = Arc::new(Mutex::new(false));
    let paused_clone = paused.clone();
    let idle_sleep = Duration::from_millis(args.idle_sleep);
    let error_sleep = Duration::from_millis(args.error_sleep);

    thread::spawn(move || {
        let mut retry_delay = Duration::from_secs(1);
        
        loop {
            // Try to open or create the file
            let file = match File::open(&log_path) {
                Ok(f) => f,
                Err(e) => match e.kind() {
                    std::io::ErrorKind::NotFound => {
                        match File::create(&log_path) {
                            Ok(f) => f,
                            Err(e) => {
                                eprintln!("Error creating log file {}: {}", log_path, e);
                                thread::sleep(retry_delay);
                                retry_delay = retry_delay.mul_f32(1.5).min(Duration::from_secs(30));
                                continue;
                            }
                        }
                    }
                    _ => {
                        eprintln!("Error opening log file {}: {}", log_path, e);
                        thread::sleep(retry_delay);
                        retry_delay = retry_delay.mul_f32(1.5).min(Duration::from_secs(30));
                        continue;
                    }
                },
            };
            
            retry_delay = Duration::from_secs(1); // Reset retry delay on successful open
            let mut reader = BufReader::new(file);
            let mut line = String::new();

            loop {
                // Check if paused, with shorter sleep duration when paused
                match paused_clone.lock() {
                    Ok(guard) => {
                        if *guard {
                            drop(guard);  // Release the lock before sleeping
                            thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                    }
                    Err(_) => {
                        eprintln!("Warning: Paused state lock is poisoned, assuming unpaused");
                    }
                }

                match reader.read_line(&mut line) {
                    Ok(0) => {
                        thread::sleep(idle_sleep);
                        continue;
                    }
                    Ok(_) => {
                        if !line.is_empty() {
                            // Safe pattern for mutex lock
                            if let Ok(mut buffer) = log_buffer_clone.lock() {
                                buffer.push(line.trim().to_string());
                            } else {
                                eprintln!("Warning: Buffer lock is poisoned, some data may be lost");
                            }
                            line.clear();
                        }
                    }
                    Err(e) => {
                        eprintln!("Error reading from log file: {}", e);
                        thread::sleep(error_sleep);
                        break; // Break inner loop to try reopening the file
                    }
                }
            }
        }
    });

    let native_options = eframe::NativeOptions {
        vsync: true,
        ..Default::default()
    };
    
    let app = LogViewerApp {
        log_buffer,
        scroll_offset: 1.0, // Start at bottom
        target_line: None,  // No fixed target line when starting (autoscroll)
        visible_lines_count: 0,
        search: SearchState::default(),
        use_regex: false,
        autoscroll: true,
        paused: paused,
        jump_to_line: String::new(),
    };

    eframe::run_native(
        "Streaming Log Viewer",
        native_options,
        Box::new(|_cc| Box::new(app)),
    )
}