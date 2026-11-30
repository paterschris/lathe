---
title: C#
description: "Configure C# language support in Zed, including language servers, formatting, and debugging."
---

# C#

C# support is available through the [C# extension](https://github.com/zed-extensions/csharp).

- Tree-sitter: [tree-sitter/tree-sitter-c-sharp](https://github.com/tree-sitter/tree-sitter-c-sharp)
- Language Servers:
  - [roslyn-language-server](https://www.nuget.org/packages/roslyn-language-server#readme)
  - [csharp-ls](https://github.com/razzmatazz/csharp-language-server)
  - [OmniSharp/omnisharp-roslyn](https://github.com/OmniSharp/omnisharp-roslyn)

Roslyn is enabled by default. To switch to csharp-ls or OmniSharp, add the following to your Zed settings file:

```json [settings]
{
  "languages": {
    "CSharp": {
      "language_servers": ["csharp-ls", "!roslyn", "!omnisharp", "..."]
    }
  }
}
```

Note: the language name used in settings is "CSharp", not "C#".

## Configuration

Roslyn can be configured with the following language server settings:

```json [settings]
{
  "lsp": {
    "roslyn": {
      "settings": {
        // Default values are shown below, along with alternative options where applicable.
        "csharp|symbol_search": {
          "dotnet_search_reference_assemblies": true
        },
        "csharp|type_members": {
          "dotnet_member_insertion_location": "atTheEnd", // or "withOtherMembersOfTheSameKind"
          "dotnet_property_generation_behavior": "preferThrowingProperties" // or "preferAutoProperties"
        },
        "csharp|completion": {
          "dotnet_show_name_completion_suggestions": true,
          "dotnet_provide_regex_completions": true,
          "dotnet_show_completion_items_from_unimported_namespaces": true,
          "dotnet_trigger_completion_in_argument_lists": true
        },
        "csharp|quick_info": {
          "dotnet_show_remarks_in_quick_info": true
        },
        "csharp|navigation": {
          "dotnet_navigate_to_decompiled_sources": true,
          "dotnet_navigate_to_source_link_and_embedded_sources": true
        },
        "csharp|highlighting": {
          "dotnet_highlight_related_json_components": true,
          "dotnet_highlight_related_regex_components": true
        },
        "csharp|inlay_hints": {
          "dotnet_enable_inlay_hints_for_parameters": true,
          "dotnet_enable_inlay_hints_for_literal_parameters": true,
          "dotnet_enable_inlay_hints_for_indexer_parameters": true,
          "dotnet_enable_inlay_hints_for_object_creation_parameters": true,
          "dotnet_enable_inlay_hints_for_other_parameters": true,
          "dotnet_suppress_inlay_hints_for_parameters_that_differ_only_by_suffix": true,
          "dotnet_suppress_inlay_hints_for_parameters_that_match_method_intent": true,
          "dotnet_suppress_inlay_hints_for_parameters_that_match_argument_name": true,
          "csharp_enable_inlay_hints_for_types": true,
          "csharp_enable_inlay_hints_for_implicit_variable_types": true,
          "csharp_enable_inlay_hints_for_lambda_parameter_types": true,
          "csharp_enable_inlay_hints_for_implicit_object_creation": true,
          "csharp_enable_inlay_hints_for_collection_expressions": true
        },
        "csharp|code_style.formatting.indentation_and_spacing": {
          "tab_width": 4,
          "indent_size": 4,
          "indent_style": "space" // or "tab"
        },
        "csharp|code_style.formatting.new_line": {
          "end_of_line": "...", // platform-specific default
          "insert_final_newline": false
        },
        "csharp|background_analysis": {
          "dotnet_analyzer_diagnostics_scope": "default", // or "none" "openFiles" "fullSolution"
          "dotnet_compiler_diagnostics_scope": "openFiles" // or "fullSolution"
        },
        "csharp|code_lens": {
          "dotnet_enable_references_code_lens": false,
          "dotnet_enable_tests_code_lens": false
        },
        "csharp|auto_insert": {
          "dotnet_enable_auto_insert": true
        },
        "csharp|projects": {
          "dotnet_binary_log_path": null,
          "dotnet_enable_automatic_restore": true,
          "dotnet_enable_file_based_programs": true,
          "dotnet_enable_file_based_programs_when_ambiguous": true
        },
        "csharp|formatting": {
          "dotnet_organize_imports_on_format": false
        }
      },
      "binary": {
        "path": "/path/to/roslyn-language-server",
        "arguments": ["--stdio", "--autoLoadProjects" /* add extra arguments */]
      }
    }
  }
}
```

csharp-ls can be configured in a Zed settings file with:

```json [settings]
{
  "lsp": {
    "csharp-ls": {
      "binary": {
        "path": "/path/to/csharp-ls",
        "arguments": [
          /* add extra arguments */
        ]
      },
      "settings": {
        // Default values are shown below.
        "logLevel": "information",
        "applyFormattingOptions": false,
        "analyzersEnabled": false,
        "useMetadataUris": true,
        "razorSupport": false,
        "solutionPathOverride": null,
        "locale": null,
        "debug": {
          "debugMode": false,
          "solutionLoadDelay": null
        }
      }
    }
  }
}
```

OmniSharp can be configured in a Zed settings file with:

```json [settings]
{
  "lsp": {
    "omnisharp": {
      "binary": {
        "path": "/path/to/OmniSharp",
        "arguments": ["-lsp" /* add extra arguments */]
      }
    }
  }
}
```

## Debugging

Lathe debugs .NET with [netcoredbg](https://github.com/Samsung/netcoredbg), the open-source .NET debugger. Microsoft's own debugger, `vsdbg`, is licensed only for Visual Studio and VS Code, so no other editor can use it. Lathe downloads netcoredbg the first time you debug, unless it is already on your `PATH`. Builds are published for macOS on Apple silicon, Linux (x64 and arm64), and Windows x64. On other platforms, build netcoredbg yourself and point Lathe at it:

```json [settings]
{
  "dap": {
    "netcoredbg": {
      "binary": "/path/to/netcoredbg"
    }
  }
}
```

You need the .NET SDK (`dotnet`) on your `PATH`.

### Without any configuration

Open a C# file and run {#action debugger::Start} ({#kb debugger::Start}). Lathe finds the project the file belongs to, and every project in the solutions around it, and lists:

- `dotnet run <Project>` for each console app, web app, and worker service. If the project's `Properties/launchSettings.json` has more than one `Project` profile, each profile gets its own entry, such as `dotnet run Api (https)`.
- `dotnet test <Project>` for each test project.
- `dotnet test <Project>: <test>` for the test method or class under your cursor.

The same tasks are available to run without the debugger from {#action task::Spawn}.

Debugging a `dotnet run` entry builds the project, asks MSBuild where the assembly landed, and launches it the way `dotnet run` would. The launch profile's `environmentVariables`, `applicationUrl` (as `ASPNETCORE_URLS`), `commandLineArgs`, and `workingDirectory` are applied. When no profile is named, the first `Project` profile is used, just like `dotnet run`. Arguments after `--` are passed to your program. For a project that targets several frameworks, the first one in `TargetFrameworks` is debugged unless the task passes `-f <framework>`.

Debugging a `dotnet test` entry builds the test project, starts the tests with the test host paused, and attaches to it. This works with VSTest (xUnit, NUnit, MSTest). Projects on Microsoft.Testing.Platform are run through its VSTest bridge for debugging, since the platform itself can't pause for a debugger outside Windows. Projects that use MSTest.Sdk, or xUnit/NUnit with their usual adapters, have the bridge. The test run's output goes to the Lathe log ({#action zed::OpenLog}). Debug one test project at a time: when a run starts several test hosts, only the first one is attached to.

Your own `dotnet run` and `dotnet test` tasks in `.zed/tasks.json` get the same treatment.

### Debug configurations

For more control, add scenarios to `.zed/debug.json`:

```json [debug]
[
  {
    "label": "Debug API",
    "adapter": "netcoredbg",
    "request": "launch",
    "program": "$ZED_WORKTREE_ROOT/src/Api/bin/Debug/net9.0/Api.dll",
    "cwd": "$ZED_WORKTREE_ROOT/src/Api",
    "env": { "ASPNETCORE_ENVIRONMENT": "Development" },
    "stopAtEntry": false,
    "justMyCode": true
  },
  {
    "label": "Build and debug API",
    "adapter": "netcoredbg",
    // Builds first, then launches the result with the launch profile applied.
    "build": {
      "command": "dotnet",
      "args": ["run", "--project", "src/Api/Api.csproj", "--launch-profile", "https"],
      "cwd": "$ZED_WORKTREE_ROOT"
    }
  },
  {
    "label": "Attach to process",
    "adapter": "netcoredbg",
    "request": "attach",
    "processId": "$ZED_PICK_PID"
  }
]
```

`.vscode/launch.json` files are also read. Configurations of type `coreclr` use netcoredbg. `preLaunchTask` isn't supported, so build first or use a `build` as shown above.

Supported options:

- `program`: the built `.dll` (or the app's executable) to launch.
- `args`, `cwd`, `env`, and `envFile` (one or more dotenv files).
- `stopAtEntry`: break on the first line of `Main`.
- `justMyCode`: skip framework and library code when stepping and breaking. On by default.
- `enableStepFiltering`: step over properties and operators.
- `symbolOptions.searchPaths`: extra directories to search for `.pdb` files.
- `processId`: the process to attach to. `$ZED_PICK_PID` shows a picker.

### Limitations

netcoredbg doesn't support Hot Reload, and it can't debug .NET Framework (only .NET Core 3.1 and later, including .NET 5+).
