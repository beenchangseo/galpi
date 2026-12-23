import java.lang.reflect.*;
import java.nio.file.*;
import java.net.*;
import java.util.*;
import java.util.stream.*;

/**
 * Prints the public and protected API of packages of the standard library and of published libraries for rules/java-library.txt, which src/java_types.rs reads.
 * A type is `#kind name<T:Bound> supertypes` (the superclass first), a field `.name type`, a method `name flags <T>return(parameters)`, a constructor of a class with type parameters `new flags (parameters)`.
 * Flags are s (static), p (protected) and a (abstract). `%T` is a type variable of the class, `^T` one of the method, `?+B` is `? extends B` and `?-B` is `? super B`.
 * An argument is a module (every package it exports), `module/package`, `file.jar/package` for a jar in /jars, or `file.jar/package.Class`. Classes are loaded without running their code.
 * Usage: measure/java-library/library.sh (Docker, JDK 21).
 */
public class Library {
    static String name(Class<?> c) { return c.getName().replace('$', '.'); }
    static String type(Type t) {
        if (t instanceof Class<?> c) return c.isArray() ? type(c.getComponentType()) + "[]" : name(c);
        if (t instanceof GenericArrayType a) return type(a.getGenericComponentType()) + "[]";
        if (t instanceof TypeVariable<?> v) return (v.getGenericDeclaration() instanceof Class<?> ? "%" : "^") + v.getName();
        if (t instanceof WildcardType w) {
            if (w.getLowerBounds().length > 0) return "?-" + type(w.getLowerBounds()[0]);
            return w.getUpperBounds()[0] == Object.class ? "?" : "?+" + type(w.getUpperBounds()[0]);
        }
        ParameterizedType p = (ParameterizedType) t;
        return name((Class<?>) p.getRawType()) + "<" + Arrays.stream(p.getActualTypeArguments()).map(Library::type).collect(Collectors.joining(",")) + ">";
    }
    static String vars(TypeVariable<?>[] vs) {
        if (vs.length == 0) return "";
        return "<" + Arrays.stream(vs).map(v -> v.getName() + (v.getBounds()[0] == Object.class ? "" : ":" + Arrays.stream(v.getBounds()).map(Library::type).collect(Collectors.joining("&")))).collect(Collectors.joining(",")) + ">";
    }
    static boolean seen(int m) { return Modifier.isPublic(m) || Modifier.isProtected(m); }
    static String flags(int m) { return (Modifier.isStatic(m) ? "s" : "") + (Modifier.isProtected(m) ? "p" : "") + (Modifier.isAbstract(m) ? "a" : ""); }
    static String parameters(Executable m) {
        String ps = Arrays.stream(m.getGenericParameterTypes()).map(Library::type).collect(Collectors.joining(";"));
        return m.isVarArgs() ? ps.substring(0, ps.length() - 2) + "..." : ps;
    }
    /** Types printed, and ancestors of printed types still to print. */
    static final Set<Class<?>> printed = new HashSet<>();
    static final Deque<Class<?>> above = new ArrayDeque<>();
    static void print(Class<?> c, StringBuilder out) {
        if (!seen(c.getModifiers()) || c.isAnonymousClass() || c.isSynthetic()) return;
        write(c, out);
    }
    static void write(Class<?> c, StringBuilder out) {
        if (!printed.add(c)) return;
        if (c.getSuperclass() != null) above.add(c.getSuperclass());
        Collections.addAll(above, c.getInterfaces());
        String kind = c.isAnnotation() ? "annotation" : c.isInterface() ? "interface" : c.isEnum() ? "enum" : c.isRecord() ? "record" : Modifier.isFinal(c.getModifiers()) ? "final" : "class";
        List<Type> up = new ArrayList<>();
        if (c.getGenericSuperclass() != null) up.add(c.getGenericSuperclass());
        Collections.addAll(up, c.getGenericInterfaces());
        out.append('#').append(kind).append(' ').append(name(c)).append(vars(c.getTypeParameters())).append(' ').append(up.stream().map(Library::type).collect(Collectors.joining(";"))).append('\n');
        List<String> lines = new ArrayList<>();
        for (Field f : c.getDeclaredFields()) if (seen(f.getModifiers()) && !f.isSynthetic()) lines.add("." + f.getName() + " " + type(f.getGenericType()));
        for (Method m : c.getDeclaredMethods()) if (seen(m.getModifiers()) && !m.isBridge() && !m.isSynthetic()) {
            lines.add(m.getName() + " " + flags(m.getModifiers()) + " " + vars(m.getTypeParameters()) + type(m.getGenericReturnType()) + "(" + parameters(m) + ")");
        }
        // What `new T<>(...)` is given says what its type arguments are.
        if (c.getTypeParameters().length > 0 && !c.isInterface() && !Modifier.isAbstract(c.getModifiers())) for (Constructor<?> m : c.getDeclaredConstructors()) if (seen(m.getModifiers()) && !m.isSynthetic()) lines.add("new " + flags(m.getModifiers()) + " " + vars(m.getTypeParameters()) + "(" + parameters(m) + ")");
        Collections.sort(lines);
        for (String l : lines) out.append(l).append('\n');
        Class<?>[] inner = c.getDeclaredClasses();
        Arrays.sort(inner, Comparator.comparing(Class::getName));
        for (Class<?> i : inner) print(i, out);
    }
    public static void main(String[] args) throws Exception {
        StringBuilder out = new StringBuilder();
        FileSystem fs = FileSystems.getFileSystem(URI.create("jrt:/"));
        List<URL> jars = new ArrayList<>();
        try (Stream<Path> s = Files.list(Path.of("/jars"))) {
            for (Path jar : s.toList()) jars.add(jar.toUri().toURL());
        }
        ClassLoader loader = new URLClassLoader(jars.toArray(URL[]::new), ClassLoader.getPlatformClassLoader());
        List<String> packages = new ArrayList<>();
        for (String arg : args) {
            if (arg.contains("/")) packages.add(arg);
            else ModuleLayer.boot().findModule(arg).orElseThrow().getDescriptor().exports().stream().filter(e -> !e.isQualified()).map(e -> arg + "/" + e.source()).sorted().forEach(packages::add);
        }
        for (String pkg : packages) {
            String from = pkg.substring(0, pkg.indexOf('/')), p = pkg.substring(pkg.indexOf('/') + 1);
            Path root = from.endsWith(".jar") ? FileSystems.newFileSystem(Path.of("/jars", from)).getPath("/") : fs.getPath("modules", from);
            Path folder = root.resolve(p.replace('.', '/'));
            if (!Files.isDirectory(folder)) {
                print(Class.forName(p, false, loader), out);
                continue;
            }
            List<String> names;
            try (Stream<Path> s = Files.list(folder)) {
                names = s.map(f -> f.getFileName().toString()).filter(f -> f.endsWith(".class") && !f.contains("$") && !f.contains("-")).sorted().toList();
            }
            for (String n : names) {
                Class<?> c;
                try {
                    c = Class.forName(p + "." + n.substring(0, n.length() - 6), false, loader);
                } catch (NoClassDefFoundError e) {
                    System.err.println("left out, its ancestor is in no jar here: " + n + " " + e.getMessage());
                    continue;
                }
                print(c, out);
            }
        }
        // A type whose ancestors are not all listed never surely lacks a supertype: add them from any package, public or not.
        while (!above.isEmpty()) write(above.poll(), out);
        System.out.print(out);
    }
}
