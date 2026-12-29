// Truth side (Java): for each call, which declaration javac resolved the called name to, for each import,
// which file or folder javac resolved it to, and for each place a field is named, where javac says that field is declared.
// Usage: java Truth <repository folder> <output prefix> [class path]     measure/truth-java.sh runs it inside a container.
//
//	<prefix>.truth.jsonl    One line per call site. Same form as truth-go, so calls-compare.mjs reads it as is.
//	        file (f), line (l), name (n), whether called bare (x), always 0 (j), whether there is an answer (r), whether there is a declaration outside the repository (o), declarations (d).
//	        A declaration is [file, name, line, kind, is definition, first line of the declaration, last line, always 0], and only those inside the repository are written.
//	<prefix>.imports.jsonl  One line per import declaration. The truth form measure/imports-compare.mjs reads.
//	        source root (project), file (file), written name (spec, prefixed with "static " if static), target (target), whether javac found that type or package (r).
//	        When the name points to a type, the target is the file declaring that type (import a.b.C, import static a.B.m, import static a.B.*, import a.B.*).
//	        When it points to a package (import a.b.*), it is the folder holding read files of that package. With several folders there is one line per folder. Outside the repository it is null.
//	<prefix>.files.jsonl    One line per .java file on disk: source root (project, null if not determined), file (file), why javac did not read it (why, "" if read).
//	<prefix>.fields.jsonl   One line per place a field or an enum constant is named, in the form measure/properties-compare.mjs reads: file, line of the name, name,
//	        always `use` (k), the declaration [file, line of the declared name] if it is in the repository (d), whether it is outside it (o). A record component is a field of the record.
//	        A place is one name (x, RED, a case label, a value of an annotation) or the last name of a selection (a.x, this.x, T.RED). Declarations and import statements are not places.
//	        d is empty and o false where javac's answer cannot be trusted, by the same tests as for a call: the type the name is selected from (doubt), or for one name the classes around and the static imports (reach).
//	standard error: a summary, counts of unread files per reason, and counts of sites without an answer per reason and per package that brought in the unknown type.
//
// All paths are relative to the repository folder, and the repository folder itself is ".". Lines count only newline characters (\n).
//
// The contract for counting call sites. The Java rule file must write the same sites with the same keys as this contract.
//
//   1. One MethodInvocationTree is one site. The calling expression is one name (f(), x=1) or a selector (a.f(), T.f(), this.f(), super.f(), x=0).
//         Java's grammar has no other form. this(...) and super(...) are sites too, named this and super.
//   2. One NewClassTree is one site (new T(...)). The name is the type's last name.
//         x=1 when the type is written as one name; x=0 when written as a.b.T or through an outer object (outer.new T()).
//         An enum constant (RED("r")) has no written new, so it is not a site. Neither is an array (new T[n]).
//   3. The key is the file, the line the name is written on, the name, and x. Not the line the expression starts on.
//         Several calls with the same key on one line are merged into one line that lists every declaration. If any of them has no answer, the merged line has none either.
//   4. The declaration is the method javac chose, overloads included. An inherited method belongs to the ancestor (class, interface) that declares it.
//         A call through an interface writes the method declared in the interface. It is not followed to the implementing method.
//         For a call to a variable or field of a functional interface type (f.apply(x)), javac gives that interface's method too. The variable or field is not written.
//   5. For new T(...), this(...) and super(...), the chosen constructor is written when it is written in the source (named as the class, kind Constructor).
//         For a constructor not written (a default constructor, a record header), the type is written (Class, Interface, Enum, Record, Annotation).
//         An anonymous class (new T(...) { }) writes T's constructor, or T when T is an interface.
//   6. An accessor written only in a record header (p.x()) writes that component (RecordComponent, not a definition).
//         Members with no written place in the source, such as an enum's values() and valueOf(), have r=true, o=false with no declaration.
//   7. Declarations in the JDK and jars are outside the repository (r=true, o=true, no declaration).
//   8. Not sites: method references (T::f, T::new) and annotations. Calls in lambda bodies and anonymous classes are sites.
//   9. A site without an answer has r=false and no declaration. The scorer counts a confirmed link at such a site as one that cannot be judged right or wrong.
//         Even when javac gave an answer, it counts as no answer when an unknown type could change that answer.
//         - javac could not resolve the name.
//         - Two or more candidates match the name and the argument count, and some argument has a type that cannot be trusted or some candidate has a parameter of unknown type.
//             javac treats an unknown type as matching anything and picks one candidate without an error.
//             Inherited candidates count too, and repository classes are read from their written declarations, because javac treats overloads with parameters of unknown type as the same method and drops one.
//             Expressions whose type cannot be trusted are expressions of unknown type, expressions of a class with unknown ancestors, and values returned by calls without an answer.
//             An expression through a field or array element (a.b, a[0]) follows the expression before it, and a variable without a written type (var, lambda parameter, loop variable) follows the expression that gave its value or the call that took the lambda.
//         - The type of the receiving side (a in a.f()) cannot be trusted.
//         - Among the ancestors of the class where the method was found is a type javac did not find. That ancestor could have a better overload.
//             For a bare call, the outer classes passed on the way to the class holding the method are checked too.
//         - The method came in through a static import, and javac did not find a static import that could bring in the same name.
//         - The file has an import a.b.C javac did not find, and the name C linked to another class. javac then picks C of the same package without an error.
//             ponytail: every site of such a file counts as having no answer. If that costs too much, exclude only the sites going through C.
//         - The class holding the declaration exists several times in the repository, and the calling file's source root does not have exactly one of them.
//         - The repository also declares a class javac found outside the repository (JDK, jar) (files imitating the JDK, unread files).
//
// Is a definition (d[4]): methods, constructors and types are definitions. Record components are not.
// The first line of a declaration is where annotations and modifiers (public, static) start, without the doc comment. The last line is the line of the closing brace or semicolon.
//
// Files javac reads. No build tool runs, so every .java file in the repository is given at once, including files in folders starting with a dot.
//     - The source root is found per file from its package declaration: the root of …/x/y/Z.java with package x.y is …. Without a package declaration, its folder is the root.
//         Files whose folder does not match the package are not read (package does not match path). Test data and template files are like that.
//     - module-info.java is not read. Given even one, javac treats every file as that module and cannot find JDK packages the module does not export.
//     - package-info.java is read like any other file. It yields only imports.
//     - Test code (src/test) and generated code checked into the repository are read like any other file. main and test are not told apart.
//     - Files with syntax errors (including syntax newer than JDK 21) are not read (syntax error).
//     - When several files have a top-level type of the same name, only the first by path is read (duplicate class).
//         ponytail: each root is not made to see its own copy first. A repository with two copies of the same classes (guava's android) loses half of them. If needed, run javac per root.
//     - javac does not accept files declaring a JDK module's package (jdk package).
//     - Read files are type-checked in one javac task, not split. The largest test repository (3,683 files) finishes within 1 GB of memory (heap limit 1,100 MB).
// Given a class path (jars and folders joined with :), javac reads library classes from it. They are read only as data (-proc:none, so annotation processors in the jars do not run either).
// Repository code is only read. No class files are made (it goes only as far as JavacTask.analyze).
//
// Some ways an unknown type changes javac's answer may remain unblocked. Comparing the truth made without jars with the truth made with jars shows them.
import com.sun.source.tree.AnnotatedTypeTree;
import com.sun.source.tree.ArrayAccessTree;
import com.sun.source.tree.ArrayTypeTree;
import com.sun.source.tree.ClassTree;
import com.sun.source.tree.CompilationUnitTree;
import com.sun.source.tree.EnhancedForLoopTree;
import com.sun.source.tree.ExpressionStatementTree;
import com.sun.source.tree.ExpressionTree;
import com.sun.source.tree.IdentifierTree;
import com.sun.source.tree.ImportTree;
import com.sun.source.tree.LambdaExpressionTree;
import com.sun.source.tree.MemberSelectTree;
import com.sun.source.tree.MethodInvocationTree;
import com.sun.source.tree.MethodTree;
import com.sun.source.tree.NewClassTree;
import com.sun.source.tree.ParameterizedTypeTree;
import com.sun.source.tree.ParenthesizedTree;
import com.sun.source.tree.Tree;
import com.sun.source.tree.TypeCastTree;
import com.sun.source.tree.VariableTree;
import com.sun.source.util.JavacTask;
import com.sun.source.util.SourcePositions;
import com.sun.source.util.TaskEvent;
import com.sun.source.util.TaskListener;
import com.sun.source.util.TreePath;
import com.sun.source.util.TreePathScanner;
import com.sun.source.util.Trees;
import java.io.IOException;
import java.io.PrintStream;
import java.io.Writer;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.stream.Stream;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.Element;
import javax.lang.model.element.ElementKind;
import javax.lang.model.element.ExecutableElement;
import javax.lang.model.element.PackageElement;
import javax.lang.model.element.TypeElement;
import javax.lang.model.element.VariableElement;
import javax.lang.model.type.ArrayType;
import javax.lang.model.type.DeclaredType;
import javax.lang.model.type.TypeKind;
import javax.lang.model.type.TypeMirror;
import javax.lang.model.util.ElementFilter;
import javax.lang.model.util.Elements;
import javax.lang.model.util.Types;
import javax.tools.Diagnostic;
import javax.tools.DiagnosticListener;
import javax.tools.JavaCompiler;
import javax.tools.JavaFileObject;
import javax.tools.StandardJavaFileManager;
import javax.tools.StandardLocation;
import javax.tools.ToolProvider;

public final class Truth {
    // [file, name, line, kind, is definition, first line of the declaration, last line]
    record Decl(String file, String name, int line, String kind, boolean defines, int first, int last) {}

    // The answer for one call expression.
    sealed interface Answer {}

    record Declared(Decl decl) implements Answer {}

    // A declaration outside the repository, or a member with no written place in the source.
    enum Elsewhere implements Answer { OUTSIDE, UNWRITTEN }

    // No answer: the reason, and the package that brought in the unknown type (null if it could not be traced).
    record None(String why, String lost) implements Answer {}

    record Key(String file, int line, String name, int lexical) {}

    record Link(String project, String file, String spec, String target, boolean resolved) {}

    // One call expression, and whether it was called bare.
    record Call(TreePath path, boolean lexical) {}

    // One place a field is named.
    record Place(String file, int line, String name, Answer answer) {}

    // One overload candidate: parameter count, whether the last parameter is an array (it may be varargs), and the package that brought in a parameter of unknown type if any ("" means it could not be traced).
    record Candidate(int parameters, boolean spread, String lost) {}

    // One .java file on disk.
    static final class Source {
        final Path path;
        final String file;
        String project;
        String packageName = "";
        List<String> types = List.of();
        String why = "";

        Source(Path path, String file) {
            this.path = path;
            this.file = file;
        }

        String folder() {
            int slash = file.lastIndexOf('/');
            return slash < 0 ? "." : file.substring(0, slash);
        }
    }

    // One file javac read, and what is used to find line numbers and imports.
    final class Unit {
        final CompilationUnitTree tree;
        final Source source;
        final CharSequence text;
        final int[] breaks;
        final Set<String> statics = new HashSet<>();     // static members imported by name
        final Set<String> lostStatics = new HashSet<>(); // those of them whose type javac did not find
        final List<String> lostStars = new ArrayList<>(); // leading names of import a.b.*, import static a.B.* that were not found
        final List<String> lostStaticStars = new ArrayList<>(); // those of them that are static. Methods come in only through these
        final Map<String, String> lostNames = new HashMap<>(); // last name → leading name of import a.b.C, import static a.B.m that were not found
        String shadowed; // the leading name of that import, if javac linked that last name to another class
        final Set<TypeElement> staticFrom = new LinkedHashSet<>(); // types of static imports javac found

        Unit(CompilationUnitTree tree, Source source) throws IOException {
            this.tree = tree;
            this.source = source;
            text = tree.getSourceFile().getCharContent(true);
            breaks = breaksOf(text);
        }

        int line(long offset) {
            int at = Arrays.binarySearch(breaks, (int) offset);
            return (at < 0 ? -at - 1 : at) + 1;
        }
    }

    static int[] breaksOf(CharSequence text) {
        int[] found = new int[text.length()];
        int count = 0;
        for (int at = 0; at < text.length(); at++) {
            if (text.charAt(at) == '\n') found[count++] = at;
        }
        return Arrays.copyOf(found, count);
    }

    static final List<String> OPTIONS = List.of("-proc:none", "-nowarn", "-Xmaxerrs", String.valueOf(Integer.MAX_VALUE));
    static final Set<ElementKind> TYPES = Set.of(ElementKind.CLASS, ElementKind.INTERFACE, ElementKind.ENUM, ElementKind.RECORD, ElementKind.ANNOTATION_TYPE);
    static final Map<ElementKind, String> KINDS = Map.of(ElementKind.CLASS, "Class", ElementKind.INTERFACE, "Interface",
        ElementKind.ENUM, "Enum", ElementKind.RECORD, "Record", ElementKind.ANNOTATION_TYPE, "Annotation");

    final Path root;
    final List<Source> sources = new ArrayList<>();
    final Map<URI, Source> byUri = new HashMap<>();
    final Map<String, Source> byFile = new HashMap<>();
    final Set<String> repoTypes = new HashSet<>();                    // top-level types the repository's files declare (including those of unread files)
    final Map<String, Set<String>> packageFolders = new HashMap<>();  // package → folders holding read files
    final Map<String, List<String>> rivals = new HashMap<>();         // file whose class another file also declares → source roots of those files
    final Map<CompilationUnitTree, Unit> units = new LinkedHashMap<>();
    final Map<Element, Answer> declared = new HashMap<>();
    final Map<Tree, Answer> answers = new HashMap<>();
    final Map<TypeElement, Map<String, List<Candidate>>> candidates = new HashMap<>();
    final List<TreePath> untyped = new ArrayList<>(); // declarations of variables without a written type
    final Map<Element, TreePath> inferred = new HashMap<>();
    final Map<TypeElement, Optional<String>> ancestors = new HashMap<>();
    final Map<Key, List<Answer>> sites = new HashMap<>();
    final List<Place> fields = new ArrayList<>();
    final Set<Link> links = new TreeSet<>(Comparator.comparing(Link::file).thenComparing(Link::spec)
        .thenComparing(Link::target, Comparator.nullsFirst(Comparator.naturalOrder())));
    final Set<URI> refused = new HashSet<>();
    final Map<Element, String> stopped = new LinkedHashMap<>(); // class javac stopped at while checking → where it stopped
    Element analyzing;
    int errors;
    int expressions;
    Trees trees;
    Types types;
    Elements elements;
    SourcePositions positions;

    Truth(Path root) {
        this.root = root;
    }

    String rel(Path path) {
        String found = root.relativize(path).toString().replace('\\', '/');
        return found.isEmpty() ? "." : found;
    }

    void walk() throws IOException {
        // Folders starting with a dot are looked at too. A linked file is seen as its target, and linked folders are not entered.
        try (Stream<Path> found = Files.walk(root)) {
            found.filter(file -> file.getFileName().toString().endsWith(".java") && Files.isRegularFile(file)).forEach(file -> {
                Source source = new Source(file, rel(file));
                sources.add(source);
                byUri.put(file.toUri(), source);
                byFile.put(source.file, source);
            });
        }
        sources.sort(Comparator.comparing(source -> source.file));
    }

    List<JavaFileObject> objects(StandardJavaFileManager files, List<Source> given) {
        List<JavaFileObject> found = new ArrayList<>();
        files.getJavaFileObjectsFromPaths(given.stream().map(source -> source.path).toList()).forEach(found::add);
        return found;
    }

    // Read each file's package and top-level types to decide its source root and any reason not to read it. No type checking.
    void scan(JavaCompiler javac, StandardJavaFileManager files) throws IOException {
        Set<URI> broken = new HashSet<>();
        DiagnosticListener<JavaFileObject> listener = found -> {
            if (found.getKind() == Diagnostic.Kind.ERROR && found.getSource() != null) broken.add(found.getSource().toUri());
        };
        List<Source> parsed = sources.stream().filter(source -> !source.path.endsWith("module-info.java")).toList();
        JavacTask task = (JavacTask) javac.getTask(null, files, listener, OPTIONS, null, objects(files, parsed));
        for (CompilationUnitTree unit : task.parse()) {
            Source source = byUri.get(unit.getSourceFile().toUri());
            source.packageName = unit.getPackageName() == null ? "" : unit.getPackageName().toString();
            source.types = unit.getTypeDecls().stream().filter(ClassTree.class::isInstance)
                .map(type -> ((ClassTree) type).getSimpleName().toString()).toList();
        }
        Map<String, Source> owners = new HashMap<>();
        for (Source source : sources) {
            String folder = source.folder();
            String tail = source.packageName.replace('.', '/');
            if (tail.isEmpty()) source.project = folder;
            else if (folder.equals(tail)) source.project = ".";
            else if (folder.endsWith("/" + tail)) source.project = folder.substring(0, folder.length() - tail.length() - 1);
            List<String> named = source.types.stream().map(type -> source.packageName.isEmpty() ? type : source.packageName + "." + type).toList();
            repoTypes.addAll(named);
            if (source.path.endsWith("module-info.java")) source.why = "module-info";
            else if (broken.contains(source.path.toUri())) source.why = "syntax error";
            else if (source.project == null) source.why = "package does not match path";
            else {
                Source first = named.stream().map(owners::get).filter(owner -> owner != null).findFirst().orElse(null);
                if (first != null) {
                    source.why = "duplicate class";
                    rivals.computeIfAbsent(first.file, file -> new ArrayList<>(List.of(first.project))).add(source.project);
                } else {
                    named.forEach(type -> owners.put(type, source));
                    packageFolders.computeIfAbsent(source.packageName, name -> new TreeSet<>()).add(folder);
                }
            }
        }
    }

    // Type-check the files to read in one javac task and write each file's imports and call sites.
    void attribute(JavaCompiler javac, StandardJavaFileManager files) throws IOException {
        DiagnosticListener<JavaFileObject> listener = found -> {
            if (found.getKind() != Diagnostic.Kind.ERROR) return;
            errors++;
            if ("compiler.err.package.in.other.module".equals(found.getCode()) && found.getSource() != null) refused.add(found.getSource().toUri());
        };
        List<Source> read = sources.stream().filter(source -> source.why.isEmpty()).toList();
        JavacTask task = (JavacTask) javac.getTask(null, files, listener, OPTIONS, null, objects(files, read));
        trees = Trees.instance(task);
        types = task.getTypes();
        elements = task.getElements();
        positions = trees.getSourcePositions();
        task.addTaskListener(new TaskListener() {
            @Override
            public void started(TaskEvent event) {
                if (event.getKind() == TaskEvent.Kind.ANALYZE) analyzing = event.getTypeElement();
            }
        });
        // Call expressions are collected before type checking, so that what javac inserts while checking (super() of a default constructor) is not counted,
        // and what it rewrites while checking (outer in outer.new T() { }) is read in its form before the rewrite.
        Map<Unit, List<Call>> calls = new LinkedHashMap<>();
        for (CompilationUnitTree tree : task.parse()) {
            Unit unit = new Unit(tree, byUri.get(tree.getSourceFile().toUri()));
            units.put(tree, unit);
            List<Call> found = new ArrayList<>();
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitMethodInvocation(MethodInvocationTree call, Void none) {
                    found.add(new Call(getCurrentPath(), call.getMethodSelect() instanceof IdentifierTree));
                    return super.visitMethodInvocation(call, none);
                }

                @Override
                public Void visitNewClass(NewClassTree created, Void none) {
                    found.add(new Call(getCurrentPath(), bare(created.getIdentifier()) instanceof IdentifierTree && created.getEnclosingExpression() == null));
                    return super.visitNewClass(created, none);
                }

                // Variables without a written type (var, lambda parameters) can be picked out only before checking. Checking makes javac fill in the type.
                @Override
                public Void visitVariable(VariableTree variable, Void none) {
                    if (variable.getType() == null) untyped.add(getCurrentPath());
                    return super.visitVariable(variable, none);
                }
            }.scan(tree, null);
            calls.put(unit, found);
        }
        // javac 21 sometimes stops on code with errors (AssertionError). The stopped class is skipped and the remaining classes are checked on.
        for (int left = read.size(); ; left--) {
            try {
                task.analyze();
                break;
            } catch (RuntimeException | AssertionError | StackOverflowError failure) {
                if (left == 0) throw failure;
                Throwable cause = failure.getCause() == null ? failure : failure.getCause();
                if (cause instanceof OutOfMemoryError memory) throw memory;
                String where = Arrays.stream(cause.getStackTrace()).map(StackTraceElement::toString)
                    .filter(frame -> frame.contains(".javac.comp.")).findFirst().orElse("");
                stopped.put(analyzing, cause.getClass().getSimpleName() + " " + where);
            }
        }
        for (TreePath variable : untyped) {
            if (element(variable) instanceof VariableElement found) inferred.put(found, variable);
        }
        calls.keySet().removeIf(unit -> {
            if (refused.contains(unit.source.path.toUri())) unit.source.why = "jdk package";
            return !unit.source.why.isEmpty();
        });
        for (Unit unit : calls.keySet()) {
            for (ImportTree imported : unit.tree.getImports()) imports(unit, imported);
            if (unit.lostNames.isEmpty()) continue;
            // javac links the name of an import it did not find to a same-named class of the same package or of import a.b.*. Answers of such files cannot be trusted.
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitIdentifier(IdentifierTree named, Void none) {
                    String from = unit.lostNames.get(named.getName().toString());
                    if (from != null && element(getCurrentPath()) instanceof TypeElement type && known(type)) unit.shadowed = from;
                    return null;
                }
            }.scan(unit.tree, null);
        }
        calls.forEach((unit, found) -> found.forEach(call -> site(unit, call.path(), call.lexical())));
        calls.keySet().forEach(this::places);
    }

    // Write every place of a file where a field or an enum constant is named. Imports are not looked at.
    void places(Unit unit) {
        for (Tree type : unit.tree.getTypeDecls()) {
            new TreePathScanner<Void, Void>() {
                @Override
                public Void visitIdentifier(IdentifierTree named, Void none) {
                    place(unit, getCurrentPath(), named.getName().toString(), positions.getStartPosition(unit.tree, named));
                    return null;
                }

                @Override
                public Void visitMemberSelect(MemberSelectTree select, Void none) {
                    String name = select.getIdentifier().toString();
                    place(unit, getCurrentPath(), name, positions.getEndPosition(unit.tree, select) - name.length());
                    return super.visitMemberSelect(select, none);
                }
            }.scan(new TreePath(new TreePath(unit.tree), type), null);
        }
    }

    void place(Unit unit, TreePath path, String name, long at) {
        // To javac this, super and class are fields too.
        if (!(element(path) instanceof VariableElement field) || !field.getKind().isField() || Set.of("this", "super", "class").contains(name)) return;
        // What javac wrote itself (the assignments it adds to a record's constructor) does not have the name at its place.
        if (at < 0 || at + name.length() > unit.text.length() || !name.contentEquals(unit.text.subSequence((int) at, (int) at + name.length()))) return;
        Answer answer = judge(unit, field);
        String lost = unit.shadowed;
        if (lost == null && path.getLeaf() instanceof MemberSelectTree select) {
            TreePath before = new TreePath(path, select.getExpression());
            if (!(element(before) instanceof TypeElement) && !(element(before) instanceof PackageElement)) lost = doubt(unit, before);
        } else if (lost == null && field.getEnclosingElement() instanceof TypeElement owner && reach(unit, path, owner, name) instanceof None none) {
            lost = none.lost() == null ? "" : none.lost();
        }
        fields.add(new Place(unit.source.file, unit.line(at), name, lost == null ? answer : new None("field cannot be trusted", lost)));
    }

    Element element(TreePath path) {
        try {
            return trees.getElement(path);
        } catch (RuntimeException | AssertionError failure) {
            return null;
        }
    }

    TypeMirror type(TreePath path) {
        try {
            return trees.getTypeMirror(path);
        } catch (RuntimeException | AssertionError failure) {
            return null;
        }
    }

    static boolean known(Element found) {
        return found != null && found.asType() != null && found.asType().getKind() != TypeKind.ERROR;
    }

    TypeElement outermost(Element found) {
        Element at = found;
        while (at != null && !(at.getEnclosingElement() instanceof PackageElement)) at = at.getEnclosingElement();
        return at instanceof TypeElement type ? type : null;
    }

    // One import: the file of the type the written name points to, or the folder of the package.
    void imports(Unit unit, ImportTree imported) {
        MemberSelectTree name = (MemberSelectTree) imported.getQualifiedIdentifier();
        boolean star = name.getIdentifier().contentEquals("*");
        TreePath whole = new TreePath(new TreePath(new TreePath(unit.tree), imported), name);
        Element found = element(star || imported.isStatic() ? new TreePath(whole, name.getExpression()) : whole);
        String spec = (imported.isStatic() ? "static " : "") + name;
        List<String> targets = new ArrayList<>();
        // seen is whether javac found it, and resolved is whether what it found can be trusted as the answer (judge).
        boolean seen = false;
        boolean resolved = false;
        if (found instanceof PackageElement named) {
            seen = resolved = elements.getPackageElement(named.getQualifiedName()) != null;
            targets.addAll(packageFolders.getOrDefault(named.getQualifiedName().toString(), Set.of()));
        } else if (found instanceof TypeElement type && known(type)) {
            Answer answer = judge(unit, type);
            seen = true;
            resolved = !(answer instanceof None);
            if (imported.isStatic()) unit.staticFrom.add(type);
            if (answer instanceof Declared written) targets.add(written.decl().file());
        }
        if (!seen && star) unit.lostStars.add(name.getExpression().toString());
        if (!seen && star && imported.isStatic()) unit.lostStaticStars.add(name.getExpression().toString());
        if (!seen && !star) unit.lostNames.put(name.getIdentifier().toString(), name.getExpression().toString());
        if (imported.isStatic() && !star) (seen ? unit.statics : unit.lostStatics).add(name.getIdentifier().toString());
        if (targets.isEmpty()) targets.add(null);
        for (String target : targets) links.add(new Link(unit.source.project, unit.source.file, spec, target, resolved));
    }

    // Write one call expression as a key and an answer.
    void site(Unit unit, TreePath path, boolean lexical) {
        Tree name;
        Answer answer;
        if (path.getLeaf() instanceof NewClassTree created) {
            // An enum constant is one the parser turned into a new expression.
            if (path.getParentPath().getLeaf() instanceof VariableTree holder && holder.getInitializer() == created) {
                Element constant = element(path.getParentPath());
                if (constant != null && constant.getKind() == ElementKind.ENUM_CONSTANT) return;
            }
            name = bare(created.getIdentifier());
        } else {
            name = ((MethodInvocationTree) path.getLeaf()).getMethodSelect();
        }
        answer = answer(unit, path);
        if (unit.shadowed != null) answer = new None("unresolved import shadowed by another class", unit.shadowed);
        expressions++;
        String text = name instanceof MemberSelectTree select ? select.getIdentifier().toString() : ((IdentifierTree) name).getName().toString();
        // A selector ends at its last name. One name starts on its own line.
        long at = name instanceof MemberSelectTree ? positions.getEndPosition(unit.tree, name) - text.length() : positions.getStartPosition(unit.tree, name);
        sites.computeIfAbsent(new Key(unit.source.file, unit.line(at), text, lexical ? 1 : 0), key -> new ArrayList<>()).add(answer);
    }

    // The answer for one call expression. When the receiver or an argument is a call, its answer is asked again, so it is cached.
    Answer answer(Unit unit, TreePath path) {
        Answer seen = answers.get(path.getLeaf());
        if (seen != null) return seen;
        Answer answer = path.getLeaf() instanceof NewClassTree created ? answerNew(unit, path, created)
            : answerCall(unit, path, (MethodInvocationTree) path.getLeaf());
        answers.put(path.getLeaf(), answer);
        return answer;
    }

    // A type name with type arguments and annotations stripped.
    static Tree bare(Tree type) {
        while (true) {
            if (type instanceof ParameterizedTypeTree applied) type = applied.getType();
            else if (type instanceof AnnotatedTypeTree annotated) type = annotated.getUnderlyingType();
            else if (type instanceof ArrayTypeTree array) type = array.getType();
            else return type;
        }
    }

    TreePath barePath(TreePath type) {
        while (true) {
            Tree leaf = type.getLeaf();
            if (leaf instanceof ParameterizedTypeTree applied) type = new TreePath(type, applied.getType());
            else if (leaf instanceof AnnotatedTypeTree annotated) type = new TreePath(type, annotated.getUnderlyingType());
            else if (leaf instanceof ArrayTypeTree array) type = new TreePath(type, array.getType());
            else return type;
        }
    }

    Answer answerNew(Unit unit, TreePath path, NewClassTree created) {
        TreePath named = barePath(new TreePath(path, created.getIdentifier()));
        Element found = element(path);
        if (created.getClassBody() != null) {
            // An anonymous class's constructor is one javac generated. Its first statement super(...) calls T's constructor.
            found = null;
            TreePath body = new TreePath(path, created.getClassBody());
            for (Tree member : created.getClassBody().getMembers()) {
                if (member instanceof MethodTree built && built.getName().contentEquals("<init>") && built.getBody() != null
                    && !built.getBody().getStatements().isEmpty()
                    && built.getBody().getStatements().get(0) instanceof ExpressionStatementTree first
                    && first.getExpression() instanceof MethodInvocationTree up) {
                    TreePath inside = new TreePath(new TreePath(new TreePath(body, built), built.getBody()), first);
                    found = element(new TreePath(inside, up));
                }
            }
            Element type = element(named);
            if (!(type instanceof TypeElement) || !known(type)) return unsolved(unit, path);
            if (!(found instanceof ExecutableElement) || found.getEnclosingElement() != type) return judge(unit, type);
        }
        if (!(found instanceof ExecutableElement chosen)) return unsolved(unit, path);
        return created(unit, path, chosen, created.getArguments());
    }

    // The constructor new T(...), this(...) or super(...) chose.
    Answer created(Unit unit, TreePath path, ExecutableElement chosen, List<? extends ExpressionTree> arguments) {
        TypeElement owner = (TypeElement) chosen.getEnclosingElement();
        String lost = vague(unit, path, arguments, candidates(owner).getOrDefault("<init>", List.of()));
        return lost != null ? new None("overload cannot be distinguished", lost) : judge(unit, chosen);
    }

    // A call javac could not resolve. If it is inside a class where checking stopped, that is written.
    None unsolved(Unit unit, TreePath path) {
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof ClassTree && stopped.containsKey(element(at))) return new None("inside class where javac stopped", null);
        }
        return new None("javac could not resolve", blame(unit, path, 0));
    }

    Answer answerCall(Unit unit, TreePath path, MethodInvocationTree call) {
        if (!(element(path) instanceof ExecutableElement chosen)) return unsolved(unit, path);
        if (chosen.getKind() == ElementKind.CONSTRUCTOR) return created(unit, path, chosen, call.getArguments());
        TypeElement owner = (TypeElement) chosen.getEnclosingElement();
        String name = chosen.getSimpleName().toString();
        TypeElement searched = null;
        if (call.getMethodSelect() instanceof MemberSelectTree select) {
            TreePath target = new TreePath(new TreePath(path, select), select.getExpression());
            String lost = doubt(unit, target);
            if (lost != null) return new None("receiver type cannot be trusted", lost);
            searched = classOf(type(target));
        } else {
            None lost = reach(unit, path, owner, name);
            if (lost != null) return lost;
            searched = holder(path, owner);
        }
        // For a name that came in through a static import, every type the file statically imports offers candidates.
        Set<TypeElement> from = new LinkedHashSet<>(searched == null && call.getMethodSelect() instanceof IdentifierTree ? unit.staticFrom : List.of());
        from.add(searched == null ? owner : searched);
        List<Candidate> named = new ArrayList<>();
        for (TypeElement type : from) {
            if (ancestor(type) != null) return new None("unknown ancestor type", ancestor(type));
            named.addAll(candidates(type).getOrDefault(name, List.of()));
        }
        String lost = vague(unit, path, call.getArguments(), named);
        return lost != null ? new None("overload cannot be distinguished", lost) : judge(unit, chosen);
    }

    // The class holding a member (method, field) written as one name: the first class, from the innermost out, that inherits or declares that member. If none, it came in through a static import.
    TypeElement holder(TreePath path, TypeElement owner) {
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof ClassTree && element(at) instanceof TypeElement enclosing
                && types.isSubtype(types.erasure(enclosing.asType()), types.erasure(owner.asType()))) return enclosing;
        }
        return null;
    }

    // If the path javac took to find a member written as one name cannot be trusted, returns the reason. Returns null if it can.
    // If any class passed on the way to the class holding that member has unknown ancestors, those ancestors could have a member of the same name.
    // The same holds when it came in through a static import and no static import that could bring in the same name was found.
    None reach(Unit unit, TreePath path, TypeElement owner, String name) {
        TypeElement holder = holder(path, owner);
        for (TreePath at = path; at != null; at = at.getParentPath()) {
            if (!(at.getLeaf() instanceof ClassTree) || !(element(at) instanceof TypeElement enclosing)) continue;
            if (ancestor(enclosing) != null) return new None("unknown ancestor type", ancestor(enclosing));
            if (enclosing == holder) return null;
        }
        if (unit.lostStatics.contains(name)) return new None("unknown static import", imported(unit, name));
        boolean certain = unit.lostStaticStars.isEmpty() || unit.statics.contains(name);
        return certain ? null : new None("unknown static import", String.join("|", unit.lostStaticStars));
    }

    // When two or more candidates match the name and argument count, javac's choice cannot be trusted if an argument's type cannot be trusted or a parameter's type is unknown.
    // javac treats an unknown type as matching anything. Then returns the package that brought in the unknown type ("" means it could not be traced), or null if it can be trusted.
    String vague(Unit unit, TreePath path, List<? extends ExpressionTree> arguments, List<Candidate> candidates) {
        List<Candidate> fitting = candidates.stream()
            .filter(candidate -> candidate.spread() ? arguments.size() >= candidate.parameters() - 1 : arguments.size() == candidate.parameters()).toList();
        if (fitting.size() < 2) return null;
        for (ExpressionTree argument : arguments) {
            String lost = doubt(unit, new TreePath(path, argument));
            if (lost != null) return lost;
        }
        return fitting.stream().map(Candidate::lost).filter(lost -> lost != null).findFirst().orElse(null);
    }

    // Returns a type's methods and constructors (<init>) by name. Inherited methods are included, and among those with the same written parameters only the lowest class's is kept.
    // Source classes are read from their written declarations (MethodTree), not from Element. javac treats a method with a parameter of unknown type
    // and another overload with the same argument count as the same method and drops one (it appears neither in Element nor in getAllMembers).
    Map<String, List<Candidate>> candidates(TypeElement type) {
        Map<String, List<Candidate>> seen = candidates.get(type);
        if (seen != null) return seen;
        Map<String, List<Candidate>> found = new HashMap<>();
        candidates.put(type, found);
        Set<String> written = new HashSet<>();
        TreePath declared = trees.getPath(type);
        if (declared != null && declared.getLeaf() instanceof ClassTree body) {
            Unit unit = units.get(declared.getCompilationUnit());
            for (Tree member : body.getMembers()) {
                if (!(member instanceof MethodTree method)) continue;
                List<? extends VariableTree> parameters = method.getParameters();
                String lost = null;
                for (VariableTree parameter : parameters) {
                    TreePath at = new TreePath(new TreePath(new TreePath(declared, method), parameter), parameter.getType());
                    if (lost == null && unknown(type(at))) lost = lostType(unit, at) == null ? "" : lostType(unit, at);
                }
                boolean spread = !parameters.isEmpty() && parameters.get(parameters.size() - 1).getType() instanceof ArrayTypeTree;
                String signature = method.getName() + parameters.stream().map(parameter -> String.valueOf(parameter.getType())).toList().toString();
                if (written.add(signature)) found.computeIfAbsent(method.getName().toString(), name -> new ArrayList<>()).add(new Candidate(parameters.size(), spread, lost));
            }
        } else {
            for (Element member : type.getEnclosedElements()) {
                if (!(member instanceof ExecutableElement method)) continue;
                String signature = method.getSimpleName() + method.getParameters().stream().map(parameter -> parameter.asType().toString()).toList().toString();
                boolean lost = method.getParameters().stream().anyMatch(parameter -> unknown(parameter.asType()));
                if (written.add(signature)) {
                    found.computeIfAbsent(method.getSimpleName().toString(), name -> new ArrayList<>())
                        .add(new Candidate(method.getParameters().size(), method.isVarArgs(), lost ? "" : null));
                }
            }
        }
        for (TypeMirror up : types.directSupertypes(type.asType())) {
            if (!(types.asElement(up) instanceof TypeElement above)) continue;
            candidates(above).forEach((name, inherited) -> {
                if (!name.equals("<init>")) found.computeIfAbsent(name, key -> new ArrayList<>()).addAll(inherited);
            });
        }
        return found;
    }

    // If the expression's type could change once the libraries are known, returns the package behind it ("" means it could not be traced); returns null if it can be trusted.
    String doubt(Unit unit, TreePath path) {
        if (path.getLeaf() instanceof ParenthesizedTree wrapped) return doubt(unit, new TreePath(path, wrapped.getExpression()));
        TypeMirror found = type(path);
        if (unknown(found)) {
            String lost = blame(unit, path, 0);
            return lost == null ? "" : lost;
        }
        if (classOf(found) != null && ancestor(classOf(found)) != null) return ancestor(classOf(found));
        // A field written as one name, like a method, may have linked elsewhere because of unknown ancestors or static imports.
        if (path.getLeaf() instanceof IdentifierTree named && element(path) instanceof VariableElement field && field.getKind().isField()
            && field.getEnclosingElement() instanceof TypeElement owner && reach(unit, path, owner, named.getName().toString()) instanceof None lost) {
            return lost.lost() == null ? "" : lost.lost();
        }
        // If the chosen method cannot be trusted, neither can the type it returns.
        if (path.getLeaf() instanceof MethodInvocationTree && answer(unit, path) instanceof None none) return none.lost() == null ? "" : none.lost();
        // An expression through a field or array element (a.b, a[0]) needs a trustworthy expression before it. Going through a type or package name (T.b) is not an expression.
        if (path.getLeaf() instanceof MemberSelectTree through) {
            TreePath before = new TreePath(path, through.getExpression());
            return element(before) instanceof TypeElement || element(before) instanceof PackageElement ? null : doubt(unit, before);
        }
        if (path.getLeaf() instanceof ArrayAccessTree indexed) return doubt(unit, new TreePath(path, indexed.getExpression()));
        // The type of a variable without a written type comes from the value held, the thing iterated over, or the call that took the lambda.
        // ponytail: only lambdas written directly as call arguments are considered. Parameters of lambdas through a conditional or return are trusted.
        if (!(path.getLeaf() instanceof IdentifierTree) || !(inferred.get(element(path)) instanceof TreePath written)) return null;
        TreePath user = written.getParentPath();
        if (((VariableTree) written.getLeaf()).getInitializer() instanceof ExpressionTree value) return doubt(unit, new TreePath(written, value));
        if (user.getLeaf() instanceof EnhancedForLoopTree loop) return doubt(unit, new TreePath(user, loop.getExpression()));
        TreePath call = user.getParentPath();
        boolean handed = user.getLeaf() instanceof LambdaExpressionTree && (call.getLeaf() instanceof MethodInvocationTree || call.getLeaf() instanceof NewClassTree);
        return handed && answer(unit, call) instanceof None none ? (none.lost() == null ? "" : none.lost()) : null;
    }

    TypeElement classOf(TypeMirror type) {
        boolean named = type != null && (type.getKind() == TypeKind.DECLARED || type.getKind() == TypeKind.TYPEVAR || type.getKind() == TypeKind.INTERSECTION);
        return named && types.asElement(types.erasure(type)) instanceof TypeElement found ? found : null;
    }

    static boolean unknown(TypeMirror type) {
        if (type == null || type.getKind() == TypeKind.ERROR) return true;
        if (type instanceof ArrayType array) return unknown(array.getComponentType());
        return type instanceof DeclaredType applied && applied.getTypeArguments().stream().anyMatch(argument -> argument.getKind() == TypeKind.ERROR);
    }

    // The package that brought in a type javac did not find among a class's ancestors ("" means it could not be traced), or null if there is none.
    String ancestor(TypeElement type) {
        Optional<String> seen = ancestors.get(type);
        if (seen != null) return seen.orElse(null);
        ancestors.put(type, Optional.empty());
        String lost = null;
        List<TypeMirror> above = new ArrayList<>(type.getInterfaces());
        above.add(0, type.getSuperclass());
        for (TypeMirror up : above) {
            if (lost != null) break;
            if (up.getKind() == TypeKind.ERROR) {
                TreePath written = trees.getPath(type);
                String name = up.toString().replaceFirst("<.*", "");
                String from = written == null ? qualifier(name) : imported(units.get(written.getCompilationUnit()), name);
                lost = from == null ? "" : from;
            } else if (up instanceof DeclaredType parent && parent.asElement() instanceof TypeElement next) {
                lost = ancestor(next);
            }
        }
        ancestors.put(type, Optional.ofNullable(lost));
        return lost;
    }

    static String qualifier(String name) {
        int dot = name.lastIndexOf('.');
        return dot < 0 ? null : name.substring(0, dot);
    }

    // The package that brought name into that file: an import naming it, a package-qualified name, an import a.b.* that was not found, then its own package, in that order.
    String imported(Unit unit, String name) {
        String first = name.contains(".") ? name.substring(0, name.indexOf('.')) : name;
        for (ImportTree imported : unit.tree.getImports()) {
            MemberSelectTree written = (MemberSelectTree) imported.getQualifiedIdentifier();
            if (written.getIdentifier().contentEquals(first)) return written.getExpression().toString();
        }
        if (name.contains(".") && Character.isLowerCase(name.charAt(0))) return qualifier(name);
        return unit.lostStars.isEmpty() ? unit.source.packageName : String.join("|", unit.lostStars);
    }

    // Traces which type an expression without an answer did not know, and returns the package that brought that type in. null if it could not be traced.
    String blame(Unit unit, TreePath path, int depth) {
        if (depth > 8 || unit == null) return null;
        Tree leaf = path.getLeaf();
        if (leaf instanceof ParenthesizedTree wrapped) return blame(unit, new TreePath(path, wrapped.getExpression()), depth + 1);
        if (leaf instanceof ArrayAccessTree indexed) return blame(unit, new TreePath(path, indexed.getExpression()), depth + 1);
        if (leaf instanceof TypeCastTree cast) return lostType(unit, new TreePath(path, cast.getType()));
        if (leaf instanceof NewClassTree created) return lostType(unit, new TreePath(path, created.getIdentifier()));
        if (leaf instanceof MethodInvocationTree call) {
            TreePath select = new TreePath(path, call.getMethodSelect());
            TypeElement searched = null;
            if (call.getMethodSelect() instanceof MemberSelectTree member) {
                TreePath target = new TreePath(select, member.getExpression());
                String through = blame(unit, target, depth + 1);
                if (through != null) return through;
                TypeMirror targetType = type(target);
                searched = classOf(targetType);
            }
            if (element(path) instanceof ExecutableElement chosen) {
                // A resolved call returns an unknown type.
                TreePath written = trees.getPath(chosen);
                if (written == null || !(written.getLeaf() instanceof MethodTree method) || method.getReturnType() == null) return null;
                return lostType(units.get(written.getCompilationUnit()), new TreePath(written, method.getReturnType()));
            }
            if (searched != null) return ancestor(searched);
            if (!(call.getMethodSelect() instanceof IdentifierTree plain)) return null;
            String name = plain.getName().toString();
            if (unit.lostStatics.contains(name)) return imported(unit, name);
            for (TreePath at = path; at != null; at = at.getParentPath()) {
                if (at.getLeaf() instanceof ClassTree && element(at) instanceof TypeElement enclosing && ancestor(enclosing) != null) return ancestor(enclosing);
            }
            return unit.lostStaticStars.isEmpty() ? null : String.join("|", unit.lostStaticStars);
        }
        if (leaf instanceof MemberSelectTree member) {
            String through = blame(unit, new TreePath(path, member.getExpression()), depth + 1);
            if (through != null) return through;
        }
        if (leaf instanceof MemberSelectTree || leaf instanceof IdentifierTree) {
            Element found = element(path);
            if (found instanceof VariableElement variable) return lostVariable(variable, depth);
            return known(found) ? null : imported(unit, leaf.toString());
        }
        return null;
    }

    // If a variable's type is unknown, follow where that type is written or the value held in the variable.
    String lostVariable(VariableElement variable, int depth) {
        TreePath written = trees.getPath(variable);
        if (written == null || !(written.getLeaf() instanceof VariableTree holder)) return null;
        Unit unit = units.get(written.getCompilationUnit());
        Tree type = holder.getType();
        if (type != null && unit != null && positions.getStartPosition(unit.tree, type) >= 0) return lostType(unit, new TreePath(written, type));
        if (holder.getInitializer() != null) return blame(unit, new TreePath(written, holder.getInitializer()), depth + 1);
        // Lambda parameters and loop variables without a written type come from the call that took the lambda or the thing iterated over.
        for (TreePath at = written.getParentPath(); at != null; at = at.getParentPath()) {
            if (at.getLeaf() instanceof MethodInvocationTree || at.getLeaf() instanceof NewClassTree) return blame(unit, at, depth + 1);
            if (at.getLeaf() instanceof EnhancedForLoopTree loop) return blame(unit, new TreePath(at, loop.getExpression()), depth + 1);
            if (at.getLeaf() instanceof ClassTree) break;
        }
        return null;
    }

    String lostType(Unit unit, TreePath written) {
        TreePath named = barePath(written);
        TypeMirror found = type(named);
        if (unit == null || found != null && found.getKind() != TypeKind.ERROR) return null;
        return imported(unit, named.getLeaf().toString());
    }

    // The declaration of what javac chose: a written place in the repository, outside the repository, or a member with no written place.
    Answer declare(Element chosen) {
        Answer seen = declared.get(chosen);
        if (seen != null) return seen;
        Answer answer;
        TreePath written = trees.getPath(chosen);
        TypeElement top = outermost(chosen);
        if (top == null || trees.getPath(top) == null) {
            answer = Elsewhere.OUTSIDE;
        } else if (chosen.getKind() == ElementKind.CONSTRUCTOR) {
            // A constructor not written points to its type.
            TypeElement owner = (TypeElement) chosen.getEnclosingElement();
            boolean explicit = written != null && elements.getOrigin(chosen) == Elements.Origin.EXPLICIT;
            answer = explicit ? row(written, owner.getSimpleName().toString(), "Constructor", true) : declare(owner);
        } else if (chosen.getKind() == ElementKind.METHOD && written != null) {
            answer = row(written, chosen.getSimpleName().toString(), "Method", true);
        } else if (chosen.getKind() == ElementKind.METHOD) {
            // For an accessor written only in a record header, the field of the same name is the place of that component.
            answer = Elsewhere.UNWRITTEN;
            if (elements.recordComponentFor((ExecutableElement) chosen) != null) {
                for (VariableElement field : ElementFilter.fieldsIn(chosen.getEnclosingElement().getEnclosedElements())) {
                    TreePath component = trees.getPath(field);
                    if (field.getSimpleName().contentEquals(chosen.getSimpleName()) && component != null) {
                        answer = row(component, field.getSimpleName().toString(), "RecordComponent", false);
                    }
                }
            }
        } else if (chosen.getKind().isField() && written != null && written.getLeaf() instanceof VariableTree) {
            answer = row(written, chosen.getSimpleName().toString(), "Field", false);
        } else if (TYPES.contains(chosen.getKind()) && written != null) {
            answer = row(written, chosen.getSimpleName().toString(), KINDS.get(chosen.getKind()), true);
        } else {
            answer = Elsewhere.UNWRITTEN;
        }
        declared.put(chosen, answer);
        return answer;
    }

    // One declaration line. The line of the name is found in the source: the name after modifiers, type parameters and return type.
    Answer row(TreePath written, String name, String kind, boolean defines) {
        Unit unit = units.get(written.getCompilationUnit());
        Tree tree = written.getLeaf();
        long from = positions.getStartPosition(unit.tree, tree);
        long last = positions.getEndPosition(unit.tree, tree);
        List<Tree> before = new ArrayList<>();
        if (tree instanceof MethodTree method) {
            before.add(method.getModifiers());
            before.addAll(method.getTypeParameters());
            if (method.getReturnType() != null) before.add(method.getReturnType());
        } else if (tree instanceof ClassTree type) {
            before.add(type.getModifiers());
        } else if (tree instanceof VariableTree variable) {
            before.add(variable.getModifiers());
            before.add(variable.getType());
        }
        long start = from;
        for (Tree part : before) start = Math.max(start, positions.getEndPosition(unit.tree, part));
        // A type has one keyword (class, interface, enum, record) before its name.
        int at = nameAt(unit.text, (int) start, name, tree instanceof ClassTree ? 1 : 0);
        return new Declared(new Decl(unit.source.file, name, unit.line(at), kind, defines, unit.line(from), unit.line(last - 1)));
    }

    // Finds where name is written from `from`, skipping comments. The first skip identifiers are skipped.
    static int nameAt(CharSequence text, int from, String name, int skip) {
        for (int at = from; at < text.length(); ) {
            char c = text.charAt(at);
            if (c == '/' && at + 1 < text.length() && text.charAt(at + 1) == '/') {
                while (at < text.length() && text.charAt(at) != '\n') at++;
            } else if (c == '/' && at + 1 < text.length() && text.charAt(at + 1) == '*') {
                int close = text.toString().indexOf("*/", at + 2);
                at = close < 0 ? text.length() : close + 2;
            } else if (Character.isJavaIdentifierStart(c)) {
                int end = at;
                while (end < text.length() && Character.isJavaIdentifierPart(text.charAt(end))) end++;
                if (skip-- <= 0 && name.contentEquals(text.subSequence(at, end))) return at;
                at = end;
            } else {
                at++;
            }
        }
        return from;
    }

    // Picks out cases where the declaration javac chose cannot be trusted as is: the same class exists several times in the repository, it belongs to a file not accepted, or a class the repository declares was found outside.
    Answer judge(Unit unit, Element chosen) {
        Answer answer = declare(chosen);
        if (answer instanceof Declared written) {
            List<String> roots = rivals.get(written.decl().file());
            Source holder = byFile.get(written.decl().file());
            if (!holder.why.isEmpty()) return new None("repository class resolved outside", null);
            if (roots != null && !(unit.source.project.equals(holder.project) && Collections.frequency(roots, holder.project) == 1)) {
                return new None("duplicate class in repository", null);
            }
        } else if (answer == Elsewhere.OUTSIDE) {
            TypeElement top = outermost(chosen);
            if (top != null && repoTypes.contains(top.getQualifiedName().toString())) return new None("repository class resolved outside", null);
        }
        return answer;
    }

    static String quote(String text) {
        if (text == null) return "null";
        StringBuilder out = new StringBuilder("\"");
        for (int at = 0; at < text.length(); at++) {
            char c = text.charAt(at);
            if (c == '"' || c == '\\') out.append('\\').append(c);
            else if (c < 0x20) out.append(String.format("\\u%04x", (int) c));
            else out.append(c);
        }
        return out.append('"').toString();
    }

    static void write(String path, List<String> rows) throws IOException {
        try (Writer out = Files.newBufferedWriter(Path.of(path), StandardCharsets.UTF_8)) {
            for (String row : rows) out.append(row).append('\n');
        }
    }

    static <K> void count(Map<K, Integer> bag, K key) {
        bag.merge(key, 1, Integer::sum);
    }

    void run(String prefix, List<Path> classpath) throws IOException {
        walk();
        JavaCompiler javac = ToolProvider.getSystemJavaCompiler();
        try (StandardJavaFileManager files = javac.getStandardFileManager(null, null, StandardCharsets.UTF_8)) {
            // The source path is set to an empty folder. Otherwise javac looks for sources on the class path (including .java inside jars).
            files.setLocationFromPaths(StandardLocation.SOURCE_PATH, List.of(Files.createTempDirectory("truth-java")));
            files.setLocationFromPaths(StandardLocation.CLASS_PATH, classpath);
            scan(javac, files);
            attribute(javac, files);
        }

        List<String> rows = new ArrayList<>();
        int inside = 0, outside = 0, unwritten = 0, unresolved = 0;
        Map<String, Integer> whys = new TreeMap<>();
        Map<String, Integer> lost = new HashMap<>();
        int lostOutside = 0, lostInside = 0, lostNowhere = 0;
        List<Key> keys = new ArrayList<>(sites.keySet());
        keys.sort(Comparator.comparing(Key::file).thenComparing(Key::line).thenComparing(Key::name).thenComparing(Key::lexical));
        for (Key key : keys) {
            List<Answer> found = sites.get(key);
            None none = found.stream().filter(None.class::isInstance).map(None.class::cast).findFirst().orElse(null);
            List<Decl> decls = none != null ? List.of() : found.stream().filter(Declared.class::isInstance).map(answer -> ((Declared) answer).decl())
                .distinct().sorted(Comparator.comparing(Decl::file).thenComparing(Decl::line).thenComparing(Decl::name)).toList();
            boolean beyond = none == null && found.contains(Elsewhere.OUTSIDE);
            if (none != null) {
                unresolved++;
                count(whys, none.why());
                // With several candidates (several import a.b.* that were not found), count it to that side only when all are outside the repository or all are inside.
                List<String> from = none.lost() == null || none.lost().isEmpty() ? List.of() : List.of(none.lost().split("\\|"));
                long ours = from.stream().filter(name -> packageFolders.containsKey(name) || repoTypes.contains(name)).count();
                if (from.isEmpty() || ours > 0 && ours < from.size()) lostNowhere++;
                else if (ours > 0) lostInside++;
                else {
                    lostOutside++;
                    count(lost, none.lost());
                }
            } else if (!decls.isEmpty()) inside++;
            else if (beyond) outside++;
            else unwritten++;
            StringBuilder row = new StringBuilder();
            row.append("{\"f\":").append(quote(key.file())).append(",\"l\":").append(key.line()).append(",\"n\":").append(quote(key.name()))
                .append(",\"x\":").append(key.lexical()).append(",\"j\":0,\"r\":").append(none == null).append(",\"o\":").append(beyond).append(",\"d\":[");
            for (Decl decl : decls) {
                if (decl != decls.get(0)) row.append(',');
                row.append('[').append(quote(decl.file())).append(',').append(quote(decl.name())).append(',').append(decl.line()).append(',')
                    .append(quote(decl.kind())).append(',').append(decl.defines()).append(',').append(decl.first()).append(',').append(decl.last()).append(",0]");
            }
            rows.add(row.append("]}").toString());
        }
        write(prefix + ".truth.jsonl", rows);

        long linked = links.stream().filter(link -> link.target() != null).count();
        write(prefix + ".imports.jsonl", links.stream().map(link -> "{\"project\":" + quote(link.project()) + ",\"file\":" + quote(link.file())
            + ",\"spec\":" + quote(link.spec()) + ",\"target\":" + quote(link.target()) + ",\"r\":" + link.resolved() + "}").toList());

        Map<String, Integer> skipped = new TreeMap<>();
        Set<String> projects = new TreeSet<>();
        for (Source source : sources) {
            if (source.why.isEmpty()) projects.add(source.project);
            else count(skipped, source.why);
        }
        write(prefix + ".files.jsonl", sources.stream().map(source -> "{\"project\":" + quote(source.project) + ",\"file\":" + quote(source.file)
            + ",\"why\":" + quote(source.why) + "}").toList());

        fields.sort(Comparator.comparing(Place::file).thenComparing(Place::line).thenComparing(Place::name));
        write(prefix + ".fields.jsonl", fields.stream().map(place -> "{\"file\":" + quote(place.file()) + ",\"line\":" + place.line() + ",\"name\":" + quote(place.name()) + ",\"k\":\"use\",\"d\":["
            + (place.answer() instanceof Declared written ? "[" + quote(written.decl().file()) + "," + written.decl().line() + "]" : "") + "],\"o\":" + (place.answer() == Elsewhere.OUTSIDE) + "}").toList());
        long known = fields.stream().filter(place -> place.answer() instanceof Declared).count();
        long beyond = fields.stream().filter(place -> place.answer() == Elsewhere.OUTSIDE).count();

        // The most memory this process used. Linux gives it in KB.
        long peak = 0;
        for (String line : Files.readAllLines(Path.of("/proc/self/status"))) {
            if (line.startsWith("VmHWM:")) peak = Long.parseLong(line.replaceAll("\\D", "")) / 1024;
        }
        PrintStream err = System.err;
        err.printf("%s: %d source roots, %d files on disk, %d files read, %d call expressions, %d call sites (in repo %d, outside %d, unwritten decl %d, unresolved %d), "
                + "%d imports (in repo %d) (javac %s, %s, %d jars, %d errors, peak RSS %dMB)%n",
            Path.of(prefix).getFileName(), projects.size(), sources.size(), units.size() - refused.size(), expressions, rows.size(), inside, outside, unwritten, unresolved,
            links.size(), linked, System.getProperty("java.version"), SourceVersion.latest(),
            classpath.stream().filter(path -> path.toString().endsWith(".jar")).count(), errors, peak);
        err.printf("  %d places of fields (in repo %d, outside %d, not trusted %d)%n", fields.size(), known, beyond, fields.size() - known - beyond);
        skipped.forEach((why, files) -> err.printf("  unread files (%s): %d%n", why, files));
        whys.forEach((why, found) -> err.printf("  unresolved sites (%s): %d%n", why, found));
        if (unresolved > 0) err.printf("  unknown types behind unresolved sites: outside packages %d, inside packages %d, untraceable %d%n", lostOutside, lostInside, lostNowhere);
        lost.entrySet().stream().sorted(Map.Entry.<String, Integer>comparingByValue().reversed().thenComparing(Map.Entry.comparingByKey())).limit(15)
            .forEach(entry -> err.printf("  missing package %s: %d sites%n", entry.getKey(), entry.getValue()));
        stopped.forEach((type, where) -> err.printf("  class where javac stopped %s: %s%n", type, where));
    }

    public static void main(String[] args) throws IOException {
        if (args.length < 2 || args.length > 3) {
            System.err.println("Usage: java Truth <repository folder> <output prefix> [classpath]");
            System.exit(2);
        }
        List<Path> classpath = args.length < 3 ? List.of() : Arrays.stream(args[2].split(":")).filter(entry -> !entry.isEmpty()).map(Path::of).toList();
        new Truth(Path.of(args[0]).toRealPath()).run(args[1], classpath);
    }
}
